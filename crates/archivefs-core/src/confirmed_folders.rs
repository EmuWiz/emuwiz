//! Systems the person confirmed once for a whole folder of games.
//!
//! A game whose file format several systems share (a `.d64`, `.adf`, `.dsk`,
//! `.tap`, ...) is only guessed from its folder, and a guess never enables
//! ordinary Play. Confirming the folder's system makes every game in it that
//! the system can use count as the person's choice, now and for games a later
//! scan finds there, across restarts and rebuilt libraries:
//!
//! * A rule is a folder, a system and the folder's storage
//!   ([`SourceRootBinding`]). A different drive or share mounted at the same
//!   path is not the folder that was confirmed: its rule stays inactive and
//!   its games are guessed again until it is confirmed there.
//! * Rules live beside the library database (written atomically, the previous
//!   version kept as a backup), so a rebuilt library gets them back.
//! * Applying a rule records the system as `confirmed_folder` evidence. It
//!   never replaces a game's own manual choice, header, RomM or verified
//!   catalogue evidence; a game whose stronger evidence says another system is
//!   reported as a conflict. A file whose format the system does not use is
//!   left out. It is never shown or counted as verified.
//! * The nearest confirmed folder wins, so a `c128` folder inside a confirmed
//!   `c64` folder can be confirmed as a C128.
//! * Undo removes the rule and the folder's confirmation rows, and each game's
//!   earlier system becomes current again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalogue_health::SourceRootBinding;
use crate::database::confirmed_folders::{
    BATCH_PAUSE, ConfirmOutcome, FolderGame, WRITE_BATCH, format_fits,
};
use crate::database::{CONFIRMED_FOLDER_SOURCE, Database, FOLDER_NAME_AUTO_SOURCE};

pub const FILE_NAME: &str = "confirmed-platform-folders.json";
/// The version before the last change.
pub const BACKUP_SUFFIX: &str = ".previous";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub folder: PathBuf,
    pub platform: String,
    /// The folder's storage when it was confirmed.
    pub binding: Option<SourceRootBinding>,
    pub confirmed_at_unix: u64,
    /// Set by EmuWiz from the folder's own name, not by the person.
    /// Kept in its own file ([`AUTO_FILE_NAME`]), never in the person's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_name: bool,
    /// A few of its files as they were when it was confirmed. An archive
    /// mounted as a folder gets new numbers at every mount, so these are what
    /// tells it is the same one ([`renew_proven`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contents: Vec<KnownFile>,
    /// The archives it was mounted from, when that could be told.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub archives: Vec<MountedArchive>,
}

/// The archive (or folder) a mount shows, by its own identity on its drive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountedArchive {
    pub path: PathBuf,
    /// The drive and folder it is in.
    pub storage: SourceRootBinding,
    pub inode: u64,
    /// `None` for a folder, whose size and date change with what is added.
    pub size: Option<u64>,
    pub modified_unix: Option<i64>,
}

impl MountedArchive {
    fn look(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let now = std::fs::metadata(path).ok()?;
        let file = now.is_file();
        Some(Self {
            path: path.to_path_buf(),
            storage: SourceRootBinding::inspect(path.parent()?)?,
            inode: now.ino(),
            size: file.then_some(now.size()),
            modified_unix: file.then_some(now.mtime()),
        })
    }

    /// Every one of `paths`, or nothing when one cannot be read.
    fn look_at_all(paths: &[PathBuf]) -> Option<Vec<Self>> {
        (!paths.is_empty())
            .then(|| paths.iter().map(|path| Self::look(path)).collect())
            .flatten()
    }

    fn same(&self, now: &Self) -> bool {
        self.storage.same_storage(&now.storage)
            && (&self.path, self.inode, self.size, self.modified_unix)
                == (&now.path, now.inode, now.size, now.modified_unix)
    }
}

/// Whether the archives mounted now are the ones `rule` was confirmed for:
/// those kept with it, all readable and the same. A confirmation that kept
/// none (made by an earlier version) is never answered for: what the library
/// knows of the files is refreshed by every scan, so it proves nothing.
fn archives_agree(rule: &Rule, now: Option<&[MountedArchive]>) -> bool {
    now.is_some_and(|now| {
        !now.is_empty()
            && rule.archives.len() == now.len()
            && rule
                .archives
                .iter()
                .zip(now)
                .all(|(then, now)| then.same(now))
    })
}

/// One file of a confirmed folder: where it is in it, its size and its date.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownFile {
    pub relative: PathBuf,
    pub size: u64,
    pub modified_unix: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    pub version: u32,
    pub rules: Vec<Rule>,
}

/// Whether a rule applies now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleState {
    Active,
    /// The folder is there, but on another drive than the one confirmed.
    OtherStorage,
    /// The same drive, but another folder at this place.
    Replaced,
    /// The numbers of its storage changed, which they do at every mount of an
    /// archive and at a restart for some drives: it may well be the same.
    Renumbered,
    /// The folder cannot be reached now.
    Away,
}

/// The store beside the library database.
pub fn store_path(database_path: &Path) -> PathBuf {
    database_path.with_file_name(FILE_NAME)
}

/// The folders EmuWiz confirmed by itself from their own name. A separate
/// file, so an older version that reads only the person's file never mistakes
/// them for the person's choices.
pub const AUTO_FILE_NAME: &str = "folder-name-rules.json";

fn auto_path(store: &Path) -> PathBuf {
    store.with_file_name(AUTO_FILE_NAME)
}

/// The person's rules and, after them, the automatic ones.
pub fn load(store: &Path) -> crate::Result<Rules> {
    let mut rules = load_file(store)?;
    let auto = load_file(&auto_path(store))?;
    // A folder in the person's file is theirs: an automatic rule for it (left
    // by going back to an older version and returning) is not read.
    let persons: Vec<PathBuf> = rules.rules.iter().map(|rule| rule.folder.clone()).collect();
    rules.rules.extend(
        auto.rules
            .into_iter()
            .filter(|rule| !persons.contains(&rule.folder))
            .map(|mut rule| {
                rule.by_name = true;
                rule
            }),
    );
    Ok(rules)
}

fn load_file(store: &Path) -> crate::Result<Rules> {
    match std::fs::read_to_string(store) {
        Ok(text) => serde_json::from_str(&text).map_err(|error| {
            crate::ArchiveFsError::Database(format!(
                "the confirmed system folders ({}) cannot be read: {error}",
                store.display()
            ))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Rules {
            version: 1,
            rules: Vec::new(),
        }),
        Err(error) => Err(crate::ArchiveFsError::Database(format!(
            "the confirmed system folders ({}) cannot be read: {error}",
            store.display()
        ))),
    }
}

/// Writes the rules atomically, keeping the version before as a backup.
fn save(store: &Path, rules: &Rules) -> crate::Result<()> {
    let (auto, person): (Vec<Rule>, Vec<Rule>) =
        rules.rules.iter().cloned().partition(|rule| rule.by_name);
    save_file(
        store,
        &Rules {
            version: rules.version,
            rules: person,
        },
    )?;
    let auto_store = auto_path(store);
    if auto.is_empty() && !auto_store.exists() {
        return Ok(());
    }
    save_file(
        &auto_store,
        &Rules {
            version: rules.version,
            rules: auto,
        },
    )
}

fn save_file(store: &Path, rules: &Rules) -> crate::Result<()> {
    let text = serde_json::to_string_pretty(rules)
        .map_err(|error| crate::ArchiveFsError::Database(error.to_string()))?;
    if let Ok(previous) = std::fs::read_to_string(store) {
        let name = store.file_name().map_or_else(
            || FILE_NAME.to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let backup = store.with_file_name(format!("{name}{BACKUP_SUFFIX}"));
        crate::atomic_write_text(&backup, &previous)?;
    }
    crate::atomic_write_text(store, &text)
}

/// What a confirmation of `folder` is tied to. A folder that is a link (a
/// system moved to another drive with a link left in its place) is tied to
/// the place the link leads to: a link that leads elsewhere later, or another
/// drive at that place, is not what was confirmed.
fn binding_of(folder: &Path) -> Option<SourceRootBinding> {
    match link_target(folder) {
        Some(target) => SourceRootBinding::inspect(&target),
        None => SourceRootBinding::inspect(folder),
    }
}

/// The place `folder` leads to when it is itself a link, every link followed.
pub fn link_target(folder: &Path) -> Option<PathBuf> {
    std::fs::symlink_metadata(folder)
        .is_ok_and(|meta| meta.file_type().is_symlink())
        .then(|| std::fs::canonicalize(folder).ok())
        .flatten()
}

pub fn state(rule: &Rule) -> RuleState {
    match (binding_of(&rule.folder), &rule.binding) {
        (None, _) => RuleState::Away,
        (Some(now), Some(then)) if now.same_storage(then) => RuleState::Active,
        (Some(now), Some(then)) => {
            // A FUSE mount's numbers say nothing after the next mount.
            let fuse = |of: &SourceRootBinding| {
                crate::catalogue_health::is_supported_area_filesystem(of.filesystem_type)
            };
            match then.same_filesystem(&now) {
                _ if fuse(then) && fuse(&now) => RuleState::Renumbered,
                Some(true) => RuleState::Replaced,
                Some(false) => RuleState::OtherStorage,
                None => RuleState::Renumbered,
            }
        }
        (Some(_), None) => RuleState::Renumbered,
    }
}

/// Files that must agree before a folder counts as the one confirmed, and how
/// many are looked at.
const PROOF_MIN: usize = 3;
const PROOF_FILES: usize = 24;

/// The file is there with the same size and date.
fn is_there(folder: &Path, file: &KnownFile) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(folder.join(&file.relative)).is_ok_and(|now| {
        now.is_file() && now.size() == file.size && now.mtime() == file.modified_unix
    })
}

/// Every known file is there. One that is not means it is not proven.
fn holds(folder: &Path, known: &[KnownFile]) -> bool {
    known.len() >= PROOF_MIN && known.iter().all(|file| is_there(folder, file))
}

/// Confirmed folders inside an archive that was mounted again: each whose
/// files and the mounted archive itself prove it is the same one is bound to the new numbers, so the person
/// need not confirm it again. Another drive, another folder at the place, or
/// an archive with other files is never taken for it. Returns the folders.
/// Reads no game: only the size and date of a few files.
pub fn renew_proven(store: &Path) -> crate::Result<Vec<PathBuf>> {
    let mut mounts = None;
    renew_where(store, |folder| {
        mounts
            .get_or_insert_with(answering_mounts)
            .answering_sources(folder)
    })
}

/// The archive mounts of this system, each given a moment to answer.
fn answering_mounts() -> crate::dat::archive_mounts::ArchiveMounts {
    let mut mounts = crate::dat::archive_mounts::ArchiveMounts::load();
    mounts.probe(std::time::Duration::from_secs(2));
    mounts
}

fn renew_where(
    store: &Path,
    mut mounted_from: impl FnMut(&Path) -> Option<Vec<PathBuf>>,
) -> crate::Result<Vec<PathBuf>> {
    let mut rules = load(store)?;
    let mut renewed = Vec::new();
    for rule in &mut rules.rules {
        if state(rule) != RuleState::Renumbered {
            continue;
        }
        let Some(sources) = mounted_from(&rule.folder) else {
            continue;
        };
        let archives = MountedArchive::look_at_all(&sources);
        if !archives_agree(rule, archives.as_deref()) {
            continue;
        }
        let Some(now) = binding_of(&rule.folder) else {
            continue;
        };
        // The same mount before and after the look.
        if holds(&rule.folder, &rule.contents) && binding_of(&rule.folder).as_ref() == Some(&now) {
            rule.binding = Some(now);
            rule.archives = archives.unwrap_or_default();
            renewed.push(rule.folder.clone());
        }
    }
    if !renewed.is_empty() {
        save(store, &rules)?;
    }
    Ok(renewed)
}

/// Whether `game` may still play as `platform` because its folder was
/// confirmed: the nearest rule above it names that system and its folder is
/// still on the storage it was confirmed on. A library row says only what was
/// true at the last scan; a folder replaced, or another drive at its path,
/// since then must not keep the permission. Anything unreadable says no.
pub fn still_applies(store: &Path, game: &Path, platform: &str) -> bool {
    let Ok(rules) = load(store) else {
        return false;
    };
    nearest(&rules.rules, game)
        .is_some_and(|rule| rule.platform == platform && state(rule) == RuleState::Active)
}

/// The nearest rule for `path` among `rules`.
pub fn nearest<'a>(rules: &'a [Rule], path: &Path) -> Option<&'a Rule> {
    rules
        .iter()
        .filter(|rule| path.starts_with(&rule.folder) && path != rule.folder)
        .max_by_key(|rule| rule.folder.components().count())
}

/// The nearest folder above `game` whose name is `platform`'s (for example
/// `.../C64/Games/Archon.d64` gives `.../C64`): the folder to offer for
/// confirmation from a game's Launch page.
pub fn suggested_folder(game: &Path, platform: &str) -> Option<PathBuf> {
    game.ancestors().skip(1).find_map(|folder| {
        let name = folder.file_name()?.to_string_lossy().into_owned();
        crate::platform::detect::nearest_platform_folder(&[name])
            .filter(|(found, _)| found.id == platform)
            .map(|_| folder.to_path_buf())
    })
}

/// What confirming or applying did, for the person to see.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub confirmed: usize,
    pub already: usize,
    /// Games with a system the person chose for them alone.
    pub own_choice: usize,
    /// Files whose format the folder's system does not use.
    pub left_out: Vec<PathBuf>,
    /// Games whose stronger evidence says another system.
    pub conflicts: Vec<Conflict>,
    /// Rules not applied: the folder is away or on other storage.
    pub inactive: Vec<(PathBuf, RuleState)>,
    /// Games in a folder further in that is named for another system: that
    /// folder is its own, as the preview shows, and they are left as they are.
    pub own_folder: Vec<PathBuf>,
    /// The person stopped it: everything it had set was taken back.
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub path: PathBuf,
    pub platform: String,
    pub source: String,
}

/// Confirms `platform` for every game in each folder in one step, and
/// applies it. A folder that cannot be reached, or one already confirmed for
/// another system, is refused before anything changes.
pub fn confirm(
    database: &mut Database,
    store: &Path,
    folders: &[(PathBuf, String)],
) -> crate::Result<Applied> {
    let rules = save_rules_for(database, store, folders, false)?;
    apply_rules(database, &rules.rules)
}

/// [`confirm`] for folders whose own name is the system's: stored as a
/// confirmation by name, which lets shared-format files start but is never
/// the person's choice and never vouches for a disc's identity.
pub fn confirm_by_name(
    database: &mut Database,
    store: &Path,
    folders: &[(PathBuf, String)],
) -> crate::Result<Applied> {
    let rules = save_rules_for(database, store, folders, true)?;
    apply_rules(database, &rules.rules)
}

/// [`confirm_by_name`] that stops between two write steps when `stop` is set:
/// what was written stays, and the result has `cancelled` set.
pub fn confirm_by_name_stoppable(
    database: &mut Database,
    store: &Path,
    folders: &[(PathBuf, String)],
    stop: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(ConfirmProgress),
) -> crate::Result<Applied> {
    let rules = save_rules_for(database, store, folders, true)?;
    apply_rules_with(database, &rules.rules, Some((stop, progress)))
}

/// [`apply`] that stops between two write steps when `stop` is set.
pub fn apply_stoppable(
    database: &mut Database,
    store: &Path,
    stop: &std::sync::atomic::AtomicBool,
) -> crate::Result<Applied> {
    let rules = load(store)?;
    if rules.rules.is_empty() {
        return Ok(Applied::default());
    }
    apply_rules_with(database, &rules.rules, Some((stop, &mut |_| {})))
}

/// How far a bulk confirmation has got, for a progress bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfirmProgress {
    /// Games looked at so far, across every folder.
    pub done: usize,
    /// Games to look at in all (known once each folder is listed).
    pub total: usize,
    /// Games given the system so far.
    pub confirmed: usize,
}

/// [`confirm`] for a large folder: reports progress after every game and
/// stops when `cancel` is set. Stopping takes back everything the run set
/// and the new rules, so a cancelled run leaves nothing half-done (the
/// result has `cancelled` set). Run it on a worker; undo stays available
/// afterwards through [`undo`].
pub fn confirm_with_progress(
    database: &mut Database,
    store: &Path,
    folders: &[(PathBuf, String)],
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(ConfirmProgress),
) -> crate::Result<Applied> {
    let before = load(store)?;
    let rules = save_rules_for(database, store, folders, false)?;
    let mut applied = apply_rules_with(database, &rules.rules, Some((cancel, progress)))?;
    if applied.cancelled {
        let touched: Vec<PathBuf> = folders.iter().map(|(folder, _)| folder.clone()).collect();
        undo(database, store, &touched)?;
        // Rules that were there before this run come back as they were.
        let mut kept = load(store)?;
        for rule in &before.rules {
            if !kept.rules.iter().any(|r| r.folder == rule.folder) {
                kept.rules.push(rule.clone());
            }
        }
        if kept != load(store)? {
            save(store, &kept)?;
            apply_rules(database, &kept.rules)?;
        }
        applied.confirmed = 0;
    }
    Ok(applied)
}

fn save_rules_for(
    database: &Database,
    store: &Path,
    folders: &[(PathBuf, String)],
    by_name: bool,
) -> crate::Result<Rules> {
    let mut rules = load(store)?;
    let now = crate::dat::sources::now_unix();
    let mut mounts = None;
    for (folder, platform) in folders {
        let binding = binding_of(folder).ok_or_else(|| {
            crate::ArchiveFsError::Database(format!(
                "{} cannot be reached, so it cannot be confirmed now",
                folder.display()
            ))
        })?;
        if folder.to_str().is_none() {
            return Err(crate::ArchiveFsError::Database(format!(
                "{} has a name EmuWiz cannot keep",
                folder.display()
            )));
        }
        // Where the storage has no identity of its own: the archive mounted
        // there and some files as they are now, to know it again by. Both, or
        // neither.
        let mut contents = Vec::new();
        let mut archives = Vec::new();
        if !crate::catalogue_health::own_filesystem_id(binding.device, &binding.filesystem_id)
            && let Some(mounted) = mounts
                .get_or_insert_with(answering_mounts)
                .answering_sources(folder)
                .and_then(|sources| MountedArchive::look_at_all(&sources))
        {
            contents = database.files_known_in_folder(folder, PROOF_FILES)?;
            contents.retain(|file| is_there(folder, file));
            if contents.len() >= PROOF_MIN {
                archives = mounted;
            } else {
                contents.clear();
            }
        }
        rules.rules.retain(|rule| &rule.folder != folder);
        rules.rules.push(Rule {
            contents,
            archives,
            folder: folder.clone(),
            platform: platform.clone(),
            binding: Some(binding),
            confirmed_at_unix: now,
            by_name,
        });
    }
    rules.version = 1;
    save(store, &rules)?;
    Ok(rules)
}

/// Takes back each folder's confirmation: the rule goes, and every game it
/// set has its earlier system again. A system the person chose for one game
/// stays. Returns how many games changed.
pub fn undo(database: &mut Database, store: &Path, folders: &[PathBuf]) -> crate::Result<usize> {
    let mut rules = load(store)?;
    let before = rules.clone();
    rules.rules.retain(|rule| !folders.contains(&rule.folder));
    let mut undone_games = Vec::new();
    for folder in folders {
        // Games marked missing too: one that comes back has no confirmation
        // left from a rule that was undone.
        for game in database.games_in_folder_with_missing(folder)? {
            // A game a nearer folder that stays confirmed covers keeps it.
            let undone = nearest(&before.rules, &game.path)
                .is_none_or(|rule| folders.contains(&rule.folder));
            if undone {
                undone_games.push(game.archive_id);
            }
        }
    }
    let changed = unconfirm_in_batches(database, &undone_games)?;
    if rules != before {
        save(store, &rules)?;
    }
    // What an outer folder that stays confirmed covers is applied again.
    apply_rules(database, &rules.rules)?;
    Ok(changed)
}

/// Applies the store's rules to the library, after a scan or a rebuild:
/// games found since get the confirmed system. Rules whose folder is away
/// or on other storage are not applied, and what they set is taken back.
pub fn apply(database: &mut Database, store: &Path) -> crate::Result<Applied> {
    if let Err(error) = renew_proven(store) {
        log::warn!("confirmed folders were not looked at again: {error}");
    }
    let rules = load(store)?;
    if rules.rules.is_empty() {
        return Ok(Applied::default());
    }
    apply_rules(database, &rules.rules)
}

fn apply_rules(database: &mut Database, rules: &[Rule]) -> crate::Result<Applied> {
    apply_rules_with(database, rules, None)
}

type Watch<'a> = (
    &'a std::sync::atomic::AtomicBool,
    &'a mut dyn FnMut(ConfirmProgress),
);

fn apply_rules_with(
    database: &mut Database,
    rules: &[Rule],
    mut watch: Option<Watch<'_>>,
) -> crate::Result<Applied> {
    let mut applied = Applied::default();
    let (mut done, mut total) = (0usize, 0usize);
    let mut active = Vec::new();
    for rule in rules {
        match state(rule) {
            RuleState::Active => active.push(rule.clone()),
            other => {
                // Another drive at this path: what was confirmed is not its.
                if other != RuleState::Away {
                    let mut covered_games = Vec::new();
                    for game in database.games_in_folder_with_missing(&rule.folder)? {
                        let covered = nearest(rules, &game.path)
                            .is_some_and(|nearest| nearest.folder == rule.folder);
                        if covered {
                            covered_games.push(game.archive_id);
                        }
                    }
                    unconfirm_in_batches(database, &covered_games)?;
                }
                applied.inactive.push((rule.folder.clone(), other));
            }
        }
    }
    for rule in &active {
        let mut to_confirm = Vec::new();
        for game in database.games_in_folder(&rule.folder)? {
            // The same decision the preview counted.
            match fate(&game, rules, &rule.folder, &rule.platform) {
                Fate::NotCovered => {}
                Fate::OwnFolder => applied.own_folder.push(game.path),
                Fate::LeftOut => applied.left_out.push(game.path),
                // Kept and Already are decided again by the write itself, so a
                // change made since the read is still respected.
                Fate::Change { .. } | Fate::Already | Fate::Kept => to_confirm.push(game),
            }
        }
        // Written a batch at a time: one commit per game would take minutes
        // on a large folder and keep every other screen from reading the
        // library meanwhile.
        total += to_confirm.len();
        for (index, batch) in to_confirm.chunks(WRITE_BATCH).enumerate() {
            // A cancel takes effect between batches: what was written so far
            // is reported, so the caller can take exactly that back.
            if let Some((cancel, _)) = watch.as_mut()
                && cancel.load(std::sync::atomic::Ordering::Relaxed)
            {
                applied.cancelled = true;
                return Ok(applied);
            }
            if index > 0 {
                std::thread::sleep(BATCH_PAUSE);
            }
            let outcomes = database.write_batch(|database| {
                batch
                    .iter()
                    .map(|game| {
                        database.confirm_folder_platform(
                            game.archive_id,
                            &rule.platform,
                            rule.by_name,
                        )
                    })
                    .collect::<crate::Result<Vec<_>>>()
            })?;
            for (game, outcome) in batch.iter().zip(outcomes) {
                match outcome {
                    ConfirmOutcome::Confirmed => applied.confirmed += 1,
                    ConfirmOutcome::Already => applied.already += 1,
                    ConfirmOutcome::OwnChoice => applied.own_choice += 1,
                    ConfirmOutcome::Conflict { platform, source } => {
                        applied.conflicts.push(Conflict {
                            path: game.path.clone(),
                            platform,
                            source,
                        })
                    }
                }
            }
            done += batch.len();
            if let Some((_, report)) = watch.as_mut() {
                report(ConfirmProgress {
                    done,
                    total,
                    confirmed: applied.confirmed,
                });
            }
        }
    }
    Ok(applied)
}

/// Takes the confirmation back for these games, a batch at a time. Returns
/// how many games' systems changed.
fn unconfirm_in_batches(database: &mut Database, games: &[i64]) -> crate::Result<usize> {
    let mut changed = 0;
    for (index, batch) in games.chunks(WRITE_BATCH).enumerate() {
        if index > 0 {
            std::thread::sleep(BATCH_PAUSE);
        }
        changed += database.write_batch(|database| {
            let mut changed = 0;
            for id in batch {
                if database.unconfirm_folder_platform(*id)? {
                    changed += 1;
                }
            }
            Ok(changed)
        })?;
    }
    Ok(changed)
}

/// One folder that could be confirmed in bulk, from the systems the library
/// already took from folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub folder: PathBuf,
    pub platform: String,
    /// Games in it that would be confirmed.
    pub games: usize,
    /// Files whose format this system does not use: left out.
    pub left_out: usize,
    /// Games in it already given another system by stronger evidence, or by
    /// the person for that game alone: left as they are.
    pub conflicts: usize,
    /// Games in it whose folder suggests a different system: the folder is
    /// mixed and is not offered.
    pub mixed: usize,
    /// Games in it that belong to a folder further in, named for another
    /// system (`amiga/Arcade/Game.zip`): the folder holds two systems.
    pub own_folder: usize,
    /// Games whose system was only a guess from the path (or another
    /// folder's confirmation): confirming this folder changes them to this
    /// system. Their own content would not change.
    pub replaced: usize,
    pub already_confirmed: bool,
    /// Whether the folder can be reached now. A folder that is away (a drive
    /// not mounted, a stale path, storage that is not answering) cannot be
    /// confirmed, and is shown that way instead of offering a button that can
    /// only refuse.
    pub reach: Reach,
}

impl Candidate {
    pub fn reachable(&self) -> bool {
        self.reach == Reach::Reachable
    }
}

/// Whether a folder can be reached now, asked of the shared bounded reader so
/// that storage which stops answering cannot stall the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Reachable,
    /// The storage answered: the folder is not there (or is not a folder).
    NotThere,
    /// The storage did not answer in time, or earlier questions to it have
    /// not ended: the folder is treated as not reachable.
    NotAnswering,
}

/// The reach a bounded answer stands for.
pub fn reach_of(
    answer: crate::source_availability::Bounded<crate::source_availability::FileFacts>,
) -> Reach {
    use crate::source_availability::Bounded;
    match answer {
        Bounded::Answered(facts) if facts.is_dir() => Reach::Reachable,
        Bounded::Answered(_) | Bounded::Absent | Bounded::Unreadable(_) => Reach::NotThere,
        Bounded::Stalled | Bounded::BudgetSpent | Bounded::NotStarted => Reach::NotAnswering,
    }
}

/// Whether `folder` can be confirmed now, asked of `prober` (never a bare
/// open on storage that may hang).
pub fn reach(prober: &crate::source_availability::SourceProber, folder: &Path) -> Reach {
    reach_of(prober.stat_bounded(folder, true))
}

/// Why a folder cannot be reached now, in terms a person can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnreachableReason {
    /// The drive it lives on is not connected or not mounted (the mount root).
    DriveNotConnected(PathBuf),
    /// The drive is there but the folder is not: moved, renamed or deleted.
    FolderMissing,
    /// A folder with the same name but different capitals is there instead.
    PathChanged(String),
    /// This copy of EmuWiz runs in a sandbox that cannot see that path.
    NotVisibleToSandbox,
    /// The system refused access.
    PermissionDenied,
    /// The storage did not answer in time.
    StorageNotAnswering,
    /// Anything else, with the system's own words.
    Other(String),
}

impl UnreachableReason {
    /// A plain sentence for the page.
    pub fn plain(&self) -> String {
        match self {
            Self::DriveNotConnected(root) => format!(
                "The drive for {} is not connected. Connect it and check again.",
                root.display()
            ),
            Self::FolderMissing => {
                "The drive is there but this folder is not. It may have been moved, renamed or deleted."
                    .into()
            }
            Self::PathChanged(name) => format!(
                "A folder called \u{201c}{name}\u{201d} is there with different capital letters. Point EmuWiz at it."
            ),
            Self::NotVisibleToSandbox => {
                "This copy of EmuWiz runs in a sandbox that cannot see that folder. The folder may be fine in the normal app."
                    .into()
            }
            Self::PermissionDenied => {
                "The computer refused access to this folder. Check its permissions.".into()
            }
            Self::StorageNotAnswering => {
                "The storage is not answering right now. Try again in a moment.".into()
            }
            Self::Other(why) => format!("The folder could not be read: {why}"),
        }
    }
}

/// Whether this process runs somewhere that hides most of the file system
/// (a Flatpak, a container, or a preview sandbox that says so).
pub fn in_sandbox() -> bool {
    Path::new("/.flatpak-info").exists()
        || Path::new("/run/.containerenv").exists()
        || std::env::var_os("EMUWIZ_SANDBOX").is_some()
}

/// The reason a folder cannot be reached, given what the bounded reader
/// answered, the text of `/proc/mounts` and whether this process is in a
/// sandbox. `None` when the answer is a folder. Pure so each case is tested.
pub fn unreachable_reason(
    folder: &Path,
    answer: &crate::source_availability::Bounded<crate::source_availability::FileFacts>,
    mounts: &str,
    sandboxed: bool,
) -> Option<UnreachableReason> {
    use crate::source_availability::Bounded;
    match answer {
        Bounded::Answered(facts) if facts.is_dir() => None,
        Bounded::Stalled | Bounded::BudgetSpent | Bounded::NotStarted => {
            Some(UnreachableReason::StorageNotAnswering)
        }
        Bounded::Unreadable(why) if why.to_ascii_lowercase().contains("permission denied") => {
            Some(UnreachableReason::PermissionDenied)
        }
        Bounded::Answered(_) => Some(UnreachableReason::Other("it is not a folder".into())),
        Bounded::Unreadable(why) => Some(UnreachableReason::Other(why.clone())),
        Bounded::Absent => {
            if let Some(root) = removable_root(folder)
                && !mounts
                    .lines()
                    .filter_map(|line| line.split_whitespace().nth(1))
                    .any(|mount| Path::new(mount) == root)
            {
                return Some(UnreachableReason::DriveNotConnected(root));
            }
            // In a sandbox a whole top-level folder (/mnt, /srv) can be hidden.
            if sandboxed
                && let Some(top) = folder.components().nth(1)
                && !Path::new("/").join(top.as_os_str()).exists()
            {
                return Some(UnreachableReason::NotVisibleToSandbox);
            }
            if let (Some(parent), Some(name)) = (folder.parent(), folder.file_name())
                && let Ok(entries) = std::fs::read_dir(parent)
            {
                let wanted = name.to_string_lossy().to_lowercase();
                for entry in entries.flatten().take(5000) {
                    let found = entry.file_name().to_string_lossy().to_string();
                    if found.to_lowercase() == wanted && found != name.to_string_lossy() {
                        return Some(UnreachableReason::PathChanged(found));
                    }
                }
            }
            Some(UnreachableReason::FolderMissing)
        }
    }
}

/// The mount root of removable-looking storage a path lives under
/// (`/mnt/X`, `/media/X`, `/run/media/USER/X`).
fn removable_root(folder: &Path) -> Option<PathBuf> {
    let parts: Vec<_> = folder.components().collect();
    let depth = match parts
        .get(1..3)?
        .iter()
        .map(|c| c.as_os_str().to_str())
        .collect::<Vec<_>>()[..]
    {
        [Some("mnt"), Some(_)] | [Some("media"), Some(_)] => 3,
        [Some("run"), Some("media")] => 5,
        _ => return None,
    };
    let root: PathBuf = parts.get(..depth)?.iter().collect();
    Some(root)
}

/// [`unreachable_reason`] for the real machine: asks the bounded reader and
/// reads `/proc/mounts`. For a worker thread.
pub fn why_unreachable(
    prober: &crate::source_availability::SourceProber,
    folder: &Path,
) -> Option<UnreachableReason> {
    let answer = prober.stat_bounded(folder, true);
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    unreachable_reason(folder, &answer, &mounts, in_sandbox())
}

/// The folders the library's folder-based systems came from, each with what
/// confirming it would do. Read-only; reads no game file.
pub fn preview(database: &Database, store: &Path) -> crate::Result<Vec<Candidate>> {
    preview_with(
        database,
        store,
        &crate::source_availability::SourceProber::live(),
    )
}

/// [`preview`] with the reader that asks whether each folder is reachable.
pub fn preview_with(
    database: &Database,
    store: &Path,
    prober: &crate::source_availability::SourceProber,
) -> crate::Result<Vec<Candidate>> {
    let rules = load(store)?.rules;
    let mut found: BTreeMap<(PathBuf, String), Candidate> = BTreeMap::new();
    // One read of the library. Each candidate folder used to scan every row
    // again (a path prefix cannot use an index), once per folder.
    let started = std::time::Instant::now();
    let mut all_games = database.all_folder_games()?;
    // Records left by a game folder the person removed are not games to
    // confirm: their folders were listed as "cannot be reached now".
    let every: Vec<&FolderGame> = all_games.iter().collect();
    let old = crate::unsystemed_folders::old_records(database, store, &every)?;
    all_games.retain(|game| !old.contains(&game.archive_id));
    log::info!(
        "confirmed folders: read {} games in {:?}",
        all_games.len(),
        started.elapsed()
    );
    for game in all_games.iter().filter(|game| {
        game.current.as_ref().is_some_and(|(_, source)| {
            matches!(
                source.as_str(),
                "folder_alias"
                    | crate::database::CUSTOM_FOLDER_ALIAS_SOURCE
                    | crate::database::SOURCE_PLATFORM_ASSIGNMENT_SOURCE
                    | CONFIRMED_FOLDER_SOURCE
                    | FOLDER_NAME_AUTO_SOURCE
            )
        })
    }) {
        let Some((platform, source)) = &game.current else {
            continue;
        };
        let folder = match source.as_str() {
            crate::database::SOURCE_PLATFORM_ASSIGNMENT_SOURCE => game.source_root.clone(),
            CONFIRMED_FOLDER_SOURCE | FOLDER_NAME_AUTO_SOURCE => {
                match nearest(&rules, &game.path) {
                    Some(rule) => rule.folder.clone(),
                    None => continue,
                }
            }
            _ => platform_folder(game, platform),
        };
        let entry = found
            .entry((folder.clone(), platform.clone()))
            .or_insert_with(|| Candidate {
                already_confirmed: rules
                    .iter()
                    .any(|rule| rule.folder == folder && &rule.platform == platform),
                folder,
                platform: platform.clone(),
                games: 0,
                left_out: 0,
                conflicts: 0,
                mixed: 0,
                own_folder: 0,
                replaced: 0,
                reach: Reach::NotAnswering,
            });
        if format_fits(game.direct, &game.path, platform) {
            entry.games += 1;
        } else {
            entry.left_out += 1;
        }
    }
    // Games under each folder that something stronger, or the person, put
    // on another system; and folder-guessed games of another system.
    let candidates: Vec<(PathBuf, String)> = found.keys().cloned().collect();
    for (folder, platform) in candidates {
        // The rules as they would be once this folder is confirmed: a game
        // under a nearer confirmed folder is that folder's, not this one's.
        let mut after = rules.clone();
        if !after
            .iter()
            .any(|rule| rule.folder == folder && rule.platform == platform)
        {
            after.push(Rule {
                folder: folder.clone(),
                platform: platform.clone(),
                binding: None,
                confirmed_at_unix: 0,
                by_name: false,
                contents: Vec::new(),
                archives: Vec::new(),
            });
        }
        let mut count = Candidate {
            games: 0,
            left_out: 0,
            conflicts: 0,
            mixed: 0,
            own_folder: 0,
            replaced: 0,
            ..found[&(folder.clone(), platform.clone())].clone()
        };
        for game in all_games
            .iter()
            .filter(|game| game.path != folder && game.path.starts_with(&folder))
        {
            // The one decision confirming makes for this game.
            match fate(game, &after, &folder, &platform) {
                Fate::NotCovered | Fate::Already => {}
                Fate::OwnFolder => count.own_folder += 1,
                Fate::LeftOut => count.left_out += 1,
                Fate::Kept => count.conflicts += 1,
                Fate::Change { guess } => {
                    count.games += 1;
                    if guess {
                        count.replaced += 1;
                    }
                    // A game whose folder names another system, outside any
                    // folder of its own: the folder is mixed.
                    if game
                        .current
                        .as_ref()
                        .is_some_and(|(other, source)| other != &platform && from_folder(source))
                    {
                        count.mixed += 1;
                    }
                }
            }
        }
        if let Some(candidate) = found.get_mut(&(folder, platform)) {
            candidate.games = count.games;
            candidate.left_out = count.left_out;
            candidate.conflicts = count.conflicts;
            candidate.mixed = count.mixed;
            candidate.own_folder = count.own_folder;
            candidate.replaced = count.replaced;
            candidate.reach = reach(prober, &candidate.folder);
        }
    }
    log::info!(
        "confirmed folders: preview of {} folders ready in {:?}",
        found.len(),
        started.elapsed()
    );
    Ok(found.into_values().collect())
}

/// The most games listed per kind for one folder's review: enough to see what
/// is in the way, never the whole of a very large folder.
pub const SAMPLE_LIMIT: usize = 20;

/// Why a game is in the way of confirming its folder, in terms a person
/// recognises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// The file's format is not one this system uses.
    FileFormat,
    /// Its folder's name points at another system.
    FolderName,
    /// The person chose a system for this game alone.
    OwnChoice,
    /// A verified catalogue (DAT) entry matched it to another system.
    VerifiedCatalogue,
    /// The file's own structure or header says another system.
    FileHeader,
    /// Another source (such as a RomM library) names another system.
    OtherSource,
}

impl Evidence {
    /// A plain sentence fragment for the review list.
    pub fn plain(self) -> &'static str {
        match self {
            Self::FileFormat => "its file format is not used by this system",
            Self::FolderName => "its folder is named for another system",
            Self::OwnChoice => "you chose another system for this game",
            Self::VerifiedCatalogue => "a verified catalogue matched it to another system",
            Self::FileHeader => "the file itself says it belongs to another system",
            Self::OtherSource => "another source names a different system",
        }
    }

    pub(crate) fn of(source: &str) -> Self {
        match source {
            crate::database::MANUAL_PLATFORM_SOURCE => Self::OwnChoice,
            crate::database::VERIFIED_DAT_PLATFORM_SOURCE
            | crate::database::DAT_ROMM_AGREEMENT_SOURCE => Self::VerifiedCatalogue,
            crate::database::ARCHIVE_MEMBER_PLATFORM_SOURCE
            | crate::database::DISC_LAYOUT_PLATFORM_SOURCE => Self::FileHeader,
            s if from_folder(s) => Self::FolderName,
            s if s.contains("header") || s.contains("structure") => Self::FileHeader,
            _ => Self::OtherSource,
        }
    }
}

/// One game named in a folder's review, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleGame {
    pub path: PathBuf,
    /// The system it has instead, when it has one.
    pub other_platform: Option<String>,
    pub evidence: Evidence,
}

/// A bounded sample of the games a folder's confirmation leaves alone, each
/// kind capped at [`SAMPLE_LIMIT`]; the counts in [`Candidate`] stay the full
/// totals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewSamples {
    /// Left as they are: stronger evidence, or the person's own choice.
    pub conflicts: Vec<SampleGame>,
    /// Left out: the file format does not fit the system.
    pub left_out: Vec<SampleGame>,
    /// In a folder named for another system: not offered.
    pub mixed: Vec<SampleGame>,
}

/// Reads the games under `folder` and names up to [`SAMPLE_LIMIT`] of each
/// kind that confirming `platform` would not change, with the evidence for
/// each. Read-only; reads no game file. It reads the folder's rows, so call
/// it from a worker, never the GUI thread.
pub fn review_samples(
    database: &Database,
    folder: &Path,
    platform: &str,
) -> crate::Result<ReviewSamples> {
    let mut samples = ReviewSamples::default();
    for game in database.games_in_folder(folder)? {
        let Some((other, source)) = &game.current else {
            continue;
        };
        if other == platform {
            if !format_fits(game.direct, &game.path, platform)
                && samples.left_out.len() < SAMPLE_LIMIT
            {
                samples.left_out.push(SampleGame {
                    path: game.path,
                    other_platform: None,
                    evidence: Evidence::FileFormat,
                });
            }
            continue;
        }
        let source = if game.in_catalogue && source != crate::database::MANUAL_PLATFORM_SOURCE {
            crate::database::VERIFIED_DAT_PLATFORM_SOURCE
        } else {
            source.as_str()
        };
        let target = if crate::database::confirmed_folders::own_content_beats_folder(source) {
            &mut samples.conflicts
        } else {
            match (from_folder(source), in_own_folder(&game, folder, platform)) {
                (true, true) => continue,
                (true, false) => &mut samples.mixed,
                // A guess from the path: the confirmation changes it.
                (false, _) => continue,
            }
        };
        if target.len() < SAMPLE_LIMIT {
            target.push(SampleGame {
                path: game.path,
                other_platform: Some(other.clone()),
                evidence: Evidence::of(source),
            });
        }
    }
    Ok(samples)
}

/// What confirming `folder` as `platform` does to one game. The preview and
/// the confirmation both decide with this, so what the page says will happen
/// is what happens. `rules` are the rules in force once the folder is
/// confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    /// A nearer confirmed folder owns the game.
    NotCovered,
    /// A folder further in is named for the game's own system: left alone.
    OwnFolder,
    /// The file's format is not one this system uses.
    LeftOut,
    /// Becomes this system; `guess`: its system was only a path guess or
    /// another folder's confirmation.
    Change { guess: bool },
    /// Already this system by this confirmation or by its own content.
    Already,
    /// Stays: its own content, a catalogue match or the person's choice.
    Kept,
}

pub(crate) fn fate(game: &FolderGame, rules: &[Rule], folder: &Path, platform: &str) -> Fate {
    if nearest(rules, &game.path).is_none_or(|nearest| nearest.folder != folder) {
        return Fate::NotCovered;
    }
    if in_own_folder(game, folder, platform) {
        return Fate::OwnFolder;
    }
    if !format_fits(game.direct, &game.path, platform) {
        return Fate::LeftOut;
    }
    let Some((current, source)) = &game.current else {
        return Fate::Change { guess: false };
    };
    if source == crate::database::MANUAL_PLATFORM_SOURCE {
        return Fate::Kept;
    }
    if game.in_catalogue && current != platform {
        return Fate::Kept;
    }
    // A rule made from a folder's name never replaces what a person set.
    if nearest(rules, &game.path).is_some_and(|rule| rule.by_name)
        && !crate::database::confirmed_folders::name_may_replace(source)
    {
        return if current == platform {
            Fate::Already
        } else {
            Fate::Kept
        };
    }
    if source == CONFIRMED_FOLDER_SOURCE && current == platform {
        return Fate::Already;
    }
    if source == FOLDER_NAME_AUTO_SOURCE
        && current == platform
        && nearest(rules, &game.path).is_some_and(|rule| rule.by_name)
    {
        return Fate::Already;
    }
    if crate::database::confirmed_folders::own_content_beats_folder(source) {
        return if current == platform {
            Fate::Already
        } else {
            Fate::Kept
        };
    }
    Fate::Change {
        guess: !from_folder(source),
    }
}

/// Whether a system came from a folder: its name, a person's own name for
/// it, or a source folder's default.
fn from_folder(source: &str) -> bool {
    matches!(
        source,
        "folder_alias"
            | crate::database::CUSTOM_FOLDER_ALIAS_SOURCE
            | crate::database::SOURCE_PLATFORM_ASSIGNMENT_SOURCE
    )
}

/// Whether `game`, under `folder`, has another system from a folder further
/// in named for it (`.../C64/C128/Game.d71`): that folder is its own
/// candidate, so confirming `folder` leaves it as it is. The preview and
/// applying use this one rule.
fn in_own_folder(game: &FolderGame, folder: &Path, platform: &str) -> bool {
    let Some((other, source)) = &game.current else {
        return false;
    };
    if other == platform || !from_folder(source) {
        return false;
    }
    let own = platform_folder(game, other);
    own != folder && own.starts_with(folder)
}

/// The folder a folder-name system came from: the nearest folder above the
/// game whose name is that system's, or the game's own folder.
fn platform_folder(game: &FolderGame, platform: &str) -> PathBuf {
    let own = game
        .path
        .parent()
        .unwrap_or(&game.source_root)
        .to_path_buf();
    let Some((found, name)) =
        crate::detect_platform_from_folder_alias_with_match(&game.path, &game.source_root)
    else {
        return own;
    };
    if found != platform {
        return own;
    }
    game.path
        .ancestors()
        .skip(1)
        .take_while(|folder| folder.starts_with(&game.source_root))
        .find(|folder| {
            folder
                .file_name()
                .is_some_and(|n| n.to_string_lossy() == name)
        })
        .map_or(own, Path::to_path_buf)
}

#[cfg(test)]
#[path = "confirmed_folders_tests.rs"]
mod tests;
