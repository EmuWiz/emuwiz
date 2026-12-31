//! Re-points ES-DE gamelist entries at games that EmuWiz moved, the ES-DE
//! twin of [`crate::retroarch_playlist_relink`].
//!
//! An ES-DE gamelist (`<ES-DE>/gamelists/<system>/gamelist.xml`) names each
//! game by a `<path>` relative to `<ROM folder>/<system>/` (`./Game.zip`).
//! Only the text of a `<path>` whose game moved changes; every other byte of
//! the file stays as it was (nothing is parsed and written back). A game that
//! left its system's ROM folder is not re-pointed, and neither is one whose
//! new name the gamelist already lists: both are reported.
//!
//! Before a file changes, a copy is kept beside it
//! (`gamelist.xml.emuwiz-before-<unix>`, staged and then renamed into place
//! without ever replacing a file). The file is read again just before it is
//! replaced, and left alone if it changed. Nothing is written while ES-DE may
//! be running, because it writes its gamelists on exit; when that cannot be
//! told, nothing is written either.
//!
//! ES-DE's downloaded covers, screenshots and videos are named after the game
//! file and are not renamed: that is ES-DE's own data. The outcome says so.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::emulator_environment::es_de_metadata::{
    MAX_SYSTEM_DIRECTORIES, canonical_game_path, configured_rom_directory, read_bounded_gamelist,
    read_bounded_list,
};
use crate::retroarch_playlist_relink::RelinkReport;

/// ES-DE's folder under `home` (gamelists, settings, downloaded media).
pub fn es_de_root(home: &Path) -> PathBuf {
    home.join("ES-DE")
}

/// The ROM folder ES-DE resolves gamelist paths against: its own
/// `ROMDirectory` setting, else `~/ROMs`, as written and as it resolves.
pub fn rom_roots(home: &Path) -> Vec<PathBuf> {
    let root = configured_rom_directory(&es_de_root(home)).unwrap_or_else(|| home.join("ROMs"));
    let mut roots = vec![root.clone()];
    if let Ok(resolved) = std::fs::canonicalize(&root)
        && resolved != root
    {
        roots.push(resolved);
    }
    roots
}

/// What one process looks like to the running check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    EsDe,
    NotEsDe,
    /// Cannot be told apart (an AppImage whose program is unreadable).
    Unsure,
}

/// The names ES-DE's program has: `es-de`, the older `emulationstation`, and
/// its AppImages (`ES-DE_x64.AppImage`). A script called `es-de-backup.sh`
/// is not ES-DE.
fn is_es_de_name(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    matches!(
        name.as_str(),
        // The kernel keeps 15 letters of a program's name.
        "es-de" | "emulationstation" | "emulationstatio" | "emulationstation-de"
    ) || (name.starts_with("es-de") || name.starts_with("emulationstation"))
        && name.ends_with(".appimage")
}

fn mentions_es_de(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("es-de") || text.contains("es_de") || text.contains("emulationstation")
}

/// Whether the program file at `path` is ES-DE by its own name, or runs from
/// ES-DE's mounted AppImage. A folder called ES-DE says nothing.
fn program_is_es_de(path: &str) -> bool {
    let path = path.trim_end_matches(" (deleted)");
    let mut parts = path.rsplit('/');
    parts.next().is_some_and(is_es_de_name)
        || parts.any(|part| part.starts_with(".mount_") && mentions_es_de(part))
}

/// Whether the system put the process in the scope of ES-DE's Flatpak
/// (`app-flatpak-org.es_de.frontend-123.scope`).
fn in_es_de_flatpak(cgroup: &str) -> bool {
    cgroup
        .split(['/', '\n'])
        .any(|part| part.starts_with("app-flatpak-") && mentions_es_de(part))
}

/// What `/proc` shows of one process.
#[derive(Debug, Clone, Copy, Default)]
pub struct Process<'a> {
    pub comm: &'a str,
    /// Its program file.
    pub exe: Option<&'a str>,
    /// Its arguments, separated by NUL.
    pub cmdline: Option<&'a str>,
    pub cgroup: Option<&'a str>,
}

/// Whether a process is ES-DE, by what it *is*: its program file, its name,
/// or its Flatpak.
///
/// Its arguments never decide: a shell, an editor, a search or a build that
/// merely mentions ES-DE is not ES-DE (such commands held a person's artwork
/// and lists back for minutes at a time, with ES-DE not started for weeks).
/// Only for an AppImage's `AppRun` whose program file cannot be read do they
/// count, on the careful side; with nothing readable it is `Unsure`.
pub fn classify(process: Process<'_>) -> Seen {
    let Process {
        comm,
        exe,
        cmdline,
        cgroup,
    } = process;
    // The name it was started under, as a path.
    let started_as = cmdline.and_then(|line| line.split('\0').next());
    if is_es_de_name(comm)
        || exe.is_some_and(program_is_es_de)
        || started_as.is_some_and(program_is_es_de)
        || cgroup.is_some_and(in_es_de_flatpak)
    {
        return Seen::EsDe;
    }
    match exe {
        // `AppRun` in a folder ES-DE's AppImage was unpacked to.
        Some(exe) if comm.trim().eq_ignore_ascii_case("AppRun") && mentions_es_de(exe) => {
            Seen::EsDe
        }
        Some(_) => Seen::NotEsDe,
        // Its program file cannot be read: its cut-off name may still tell.
        None if comm.len() >= 15 && mentions_es_de(comm) => Seen::Unsure,
        None if comm.trim().eq_ignore_ascii_case("AppRun") => match cmdline {
            Some(line) if mentions_es_de(line) => Seen::EsDe,
            None | Some("") => Seen::Unsure,
            Some(_) => Seen::NotEsDe,
        },
        None => Seen::NotEsDe,
    }
}

/// Whether ES-DE may be running: any process that is ES-DE, or that cannot
/// be told apart from it (read-only `/proc` scan).
pub fn es_de_may_be_running() -> bool {
    es_de_may_be_running_in(Path::new("/proc"))
}

fn es_de_may_be_running_in(processes: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(processes) else {
        return false;
    };
    let text = |path: PathBuf| {
        std::fs::read(path)
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let dir = entry.path();
        let Some(comm) = text(dir.join("comm")) else {
            return false;
        };
        let exe = std::fs::read_link(dir.join("exe"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        classify(Process {
            comm: comm.trim(),
            exe: exe.as_deref(),
            cmdline: text(dir.join("cmdline")).as_deref(),
            cgroup: text(dir.join("cgroup")).as_deref(),
        }) != Seen::NotEsDe
    })
}

pub(crate) fn decode(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let end = rest[at..].find(';')? + at;
        let entity = &rest[at + 1..end];
        let ch = match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = if let Some(hex) = entity.strip_prefix("#x") {
                    u32::from_str_radix(hex, 16).ok()?
                } else {
                    entity.strip_prefix('#')?.parse().ok()?
                };
                char::from_u32(code)?
            }
        };
        out.push(ch);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

pub(crate) fn encode(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// One game in a gamelist: its `<path>` text span and its whole
/// `<game>`/`<folder>` element span (byte ranges).
#[derive(Debug, Clone, Copy)]
struct EntrySpan {
    path: (usize, usize),
    element: (usize, usize),
}

/// Each game of a gamelist: a `<path>` element directly inside a `<game>`
/// or `<folder>` of the root, found by XML tokenising, so a `<path>` inside
/// a comment, CDATA section or processing instruction is never taken for
/// one. A `<path>` holding anything but plain text and entity references is
/// left out. `None` when the text is not well-formed XML.
fn entry_spans(xml: &str) -> Option<Vec<EntrySpan>> {
    use quick_xml::events::Event;
    // The reader skips a byte-order mark without counting it in its position.
    if let Some(rest) = xml.strip_prefix('\u{feff}') {
        let by = xml.len() - rest.len();
        let shift = |(start, end): (usize, usize)| (start + by, end + by);
        return entry_spans(rest).map(|entries| {
            entries
                .into_iter()
                .map(|entry| EntrySpan {
                    path: shift(entry.path),
                    element: shift(entry.element),
                })
                .collect()
        });
    }
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut stack: Vec<Vec<u8>> = Vec::new();
    // Where the open `<path>`'s text starts, and whether it is plain text.
    let mut open: Option<(usize, bool)> = None;
    // The open game element's start, and its path span once read.
    let mut element: Option<(usize, Option<(usize, usize)>)> = None;
    let mut spans = Vec::new();
    loop {
        let before = usize::try_from(reader.buffer_position()).ok()?;
        match reader.read_event().ok()? {
            Event::Start(start) => {
                if let Some((_, plain)) = &mut open {
                    *plain = false;
                }
                let name = start.name().as_ref().to_vec();
                if stack.len() == 1 && matches!(name.as_slice(), b"game" | b"folder") {
                    element = Some((before, None));
                }
                if open.is_none()
                    && name == b"path"
                    && stack.len() == 2
                    && matches!(stack[1].as_slice(), b"game" | b"folder")
                {
                    open = Some((usize::try_from(reader.buffer_position()).ok()?, true));
                }
                stack.push(name);
            }
            Event::End(end) => {
                if stack.len() == 3
                    && end.name().as_ref() == b"path"
                    && let Some((start, plain)) = open.take()
                    && plain
                    && let Some((_, path)) = &mut element
                    && path.is_none()
                {
                    *path = Some((start, before));
                }
                if stack.len() == 2
                    && let Some((start, path)) = element.take()
                    && let Some(path) = path
                {
                    let after = usize::try_from(reader.buffer_position()).ok()?;
                    spans.push(EntrySpan {
                        path,
                        element: (start, after),
                    });
                }
                stack.pop();
            }
            Event::Empty(_) | Event::CData(_) | Event::Comment(_) | Event::PI(_) => {
                if let Some((_, plain)) = &mut open {
                    *plain = false;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    stack.is_empty().then_some(spans)
}

/// The `<path>` text spans of [`entry_spans`].
fn path_spans(xml: &str) -> Option<Vec<(usize, usize)>> {
    entry_spans(xml).map(|entries| entries.iter().map(|entry| entry.path).collect())
}

/// Whether `xml` is well-formed (read to the end without an error).
fn well_formed(xml: &str) -> bool {
    path_spans(xml).is_some()
}

/// The new path for `game` if it, or the game folder it sits in, moved.
fn moved_to(game: &Path, moves: &BTreeMap<PathBuf, PathBuf>) -> Option<PathBuf> {
    let old = game.ancestors().find(|a| moves.contains_key(*a))?;
    let new = moves.get(old)?;
    let rest = game.strip_prefix(old).ok()?;
    Some(if rest.as_os_str().is_empty() {
        new.clone()
    } else {
        new.join(rest)
    })
}

/// One gamelist's new text: `Ok(None)` when no entry refers to a moved game.
/// Returns the text, the entries re-pointed and why any were left as they
/// were. `Err` when the gamelist, or the text it would become, is not
/// well-formed XML.
pub fn relink_text(
    xml: &str,
    system: &str,
    roots: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Result<Option<(String, usize, Vec<String>)>, String> {
    let spans = path_spans(xml).ok_or("not well-formed XML, so it was not changed")?;
    // Every game the gamelist names, under each form of the ROM folder.
    let listed: BTreeSet<PathBuf> = spans
        .iter()
        .filter_map(|&(start, end)| decode(&xml[start..end]))
        .flat_map(|raw| {
            roots
                .iter()
                .filter_map(|root| canonical_game_path(root, system, &raw))
                .collect::<Vec<_>>()
        })
        .collect();
    let mut out = String::with_capacity(xml.len());
    let mut last = 0;
    let mut changed = 0;
    let mut left = Vec::new();
    let mut touched = false;
    for &(start, end) in &spans {
        let Some(raw) = decode(&xml[start..end]) else {
            continue;
        };
        // The entry's game under a form of the ROM folder, and where it went.
        let Some((game, root, new)) = roots.iter().find_map(|root| {
            let game = canonical_game_path(root, system, &raw)?;
            let new = moved_to(&game, moves)?;
            Some((game, root, new))
        }) else {
            continue;
        };
        touched = true;
        let Some(relative) = new
            .strip_prefix(root.join(system))
            .ok()
            .filter(|rest| !rest.as_os_str().is_empty())
        else {
            left.push(format!(
                "{} moved out of the {system} ROM folder, so its entry was left as it was",
                game.display()
            ));
            continue;
        };
        if roots
            .iter()
            .any(|r| listed.contains(&r.join(system).join(relative)))
        {
            left.push(format!(
                "{} is already listed under its new name, so the old entry was left as it was",
                game.display()
            ));
            continue;
        }
        out.push_str(&xml[last..start]);
        out.push_str(&encode(&format!("./{}", relative.to_string_lossy())));
        last = end;
        changed += 1;
    }
    if !touched {
        return Ok(None);
    }
    out.push_str(&xml[last..]);
    if !well_formed(&out) {
        return Err("the updated text would not be well-formed XML, so it was not changed".into());
    }
    Ok(Some((out, changed, left)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seal {
    pub(crate) bytes: Vec<u8>,
    limit: usize,
    dev: u64,
    ino: u64,
}

pub(crate) fn seal(path: &Path) -> Result<Seal, String> {
    seal_within(path, 8 * 1024 * 1024)
}

/// [`seal`] for a list allowed to be larger than ES-DE's own.
pub(crate) fn seal_within(path: &Path, limit: usize) -> Result<Seal, String> {
    use std::os::unix::fs::MetadataExt;
    let bytes = read_bounded_list(path, limit)?;
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    Ok(Seal {
        bytes,
        limit,
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

thread_local! {
    static BACKUP_HOME: std::cell::RefCell<Option<(PathBuf, String)>> =
        const { std::cell::RefCell::new(None) };
}

/// While held, the backups [`keep_backup`] makes go to `folder` (EmuWiz's own
/// recovery storage, outside every folder a game program scans), one per list
/// per `operation`: a later write of the same list in the same operation keeps
/// the backup already there (the list as it was before the operation), never
/// another. Held by the follow of a rename; without it a backup is kept beside
/// the list as before.
pub struct BackupHome(());

impl BackupHome {
    pub fn enter(folder: PathBuf, operation: String) -> Self {
        BACKUP_HOME.with(|home| *home.borrow_mut() = Some((folder, operation)));
        Self(())
    }
}

impl Drop for BackupHome {
    fn drop(&mut self) {
        BACKUP_HOME.with(|home| *home.borrow_mut() = None);
    }
}

/// The file name a list's backup has in the recovery folder: the operation and
/// the list's whole path, so lists of the same name in other folders never meet.
fn recovery_name(operation: &str, file: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let flat: String = file
        .to_string_lossy()
        .chars()
        .map(|c| if c == '/' || c == '\\' { '_' } else { c })
        .collect();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    file.hash(&mut hasher);
    let flat: String = flat
        .chars()
        .rev()
        .take(120)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{operation}.{:016x}.{flat}.emuwiz-before", hasher.finish())
}

/// [`keep_backup`] into the recovery folder `home`: the first backup of this
/// list in this operation is kept, a later request answers with it.
fn keep_backup_in(
    home: &Path,
    operation: &str,
    file: &Path,
    bytes: &[u8],
    stamp: u64,
) -> Result<PathBuf, String> {
    use crate::dat::rename_apply::noclobber::{NoClobberError, rename_noreplace};
    use std::io::Write;
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(home)
        .map_err(|e| format!("could not keep a backup: {e}"))?;
    let backup = home.join(recovery_name(operation, file));
    let staging = home.join(format!(".staging-{}-{stamp}", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .and_then(|mut out| {
            out.write_all(bytes)?;
            out.sync_all()
        })
        .map_err(|e| format!("could not keep a backup: {e}"))?;
    match rename_noreplace(&staging, &backup) {
        Ok(()) => Ok(backup),
        // The list's first backup of this operation is already there.
        Err(NoClobberError::DestinationExists) => {
            let _ = std::fs::remove_file(&staging);
            Ok(backup)
        }
        Err(error) => {
            let _ = std::fs::remove_file(&staging);
            Err(format!("could not keep a backup: {error}"))
        }
    }
}

/// Keeps `bytes` beside `file` as `<name>.emuwiz-before-<stamp>[-n]`: staged
/// in a file of its own, then renamed into place without ever replacing one.
/// Only that staging file is ever removed, never a backup.
fn keep_backup(file: &Path, bytes: &[u8], stamp: u64) -> Result<PathBuf, String> {
    if let Some((home, operation)) = BACKUP_HOME.with(|home| home.borrow().clone()) {
        return keep_backup_in(&home, &operation, file, bytes, stamp);
    }
    use crate::dat::rename_apply::noclobber::{NoClobberError, rename_noreplace};
    use std::io::Write;
    let name = file
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let staging = file.with_file_name(format!(
        ".{name}.emuwiz-staging-{}-{stamp}",
        std::process::id()
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .and_then(|mut out| {
            out.write_all(bytes)?;
            out.sync_all()
        })
        .map_err(|e| format!("could not keep a backup: {e}"))?;
    for attempt in 0..100 {
        let backup = if attempt == 0 {
            file.with_file_name(format!("{name}.emuwiz-before-{stamp}"))
        } else {
            file.with_file_name(format!("{name}.emuwiz-before-{stamp}-{attempt}"))
        };
        match rename_noreplace(&staging, &backup) {
            Ok(()) => return Ok(backup),
            Err(NoClobberError::DestinationExists) => continue,
            Err(error) => {
                let _ = std::fs::remove_file(&staging);
                return Err(format!("could not keep a backup: {error}"));
            }
        }
    }
    let _ = std::fs::remove_file(&staging);
    Err("could not keep a backup: no free backup name".into())
}

/// Re-points the gamelists under `es_de_root` at the moved games, unless
/// ES-DE may be running.
pub fn relink_gamelists(
    es_de_root: &Path,
    roots: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> RelinkReport {
    relink_gamelists_with(es_de_root, roots, moves, es_de_may_be_running())
}

pub fn relink_gamelists_with(
    es_de_root: &Path,
    roots: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
    running: bool,
) -> RelinkReport {
    relink_gamelists_checked(es_de_root, roots, moves, running, None)
}

/// [`relink_gamelists_with`] for an Undo: `expected` holds each entry moved
/// to another system as it was written there (by the game's path there). An
/// entry is moved back only if it is still exactly that; one edited since,
/// or with no record, is left with why.
pub fn relink_gamelists_checked(
    es_de_root: &Path,
    roots: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
    running: bool,
    expected: Option<&BTreeMap<PathBuf, String>>,
) -> RelinkReport {
    let mut report = RelinkReport::default();
    if moves.is_empty() {
        return report;
    }
    let Ok(entries) = std::fs::read_dir(es_de_root.join("gamelists")) else {
        return report;
    };
    if running {
        report.retroarch_running = true;
        return report;
    }
    let stamp = crate::dat::sources::now_unix();
    // A game moved to another system's folder takes its entry with it;
    // every other move is followed in place.
    let known = es_de_systems(es_de_root, roots);
    let (cross, same): (BTreeMap<PathBuf, PathBuf>, BTreeMap<PathBuf, PathBuf>) = moves
        .iter()
        .map(|(old, new)| (old.clone(), new.clone()))
        .partition(|(old, new)| !matches!(cross_system(&known, old, new), Ok(None)));
    let moves = &same;
    let mut systems: Vec<_> = entries.flatten().collect();
    systems.sort_by_key(|entry| entry.file_name());
    for directory in systems.into_iter().take(MAX_SYSTEM_DIRECTORIES) {
        if !directory.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let system = directory.file_name().to_string_lossy().into_owned();
        let file = directory.path().join("gamelist.xml");
        if std::fs::symlink_metadata(&file).is_err() {
            continue;
        }
        let first = match seal(&file) {
            Ok(first) => first,
            Err(why) => {
                report.skipped.push((file, why));
                continue;
            }
        };
        let Ok(text) = std::str::from_utf8(&first.bytes) else {
            report.skipped.push((file, "not UTF-8 text".into()));
            continue;
        };
        let (new_text, count, left) = match relink_text(text, &system, roots, moves) {
            Ok(Some(found)) => found,
            Ok(None) => continue,
            Err(why) => {
                // Only worth reporting when the file mentions a moved game.
                if moves.keys().any(|old| {
                    old.file_name()
                        .is_some_and(|name| text.contains(&*name.to_string_lossy()))
                }) {
                    report.skipped.push((file, why));
                }
                continue;
            }
        };
        for why in left {
            report.skipped.push((file.clone(), why));
        }
        if count == 0 {
            continue;
        }
        match replace_checked(&file, &first, &new_text, stamp) {
            Ok(backup) => {
                report.items += count;
                report.rewritten.push((file, backup));
            }
            Err(why) => report.skipped.push((file, why)),
        }
    }
    for (old, new) in &cross {
        transfer(es_de_root, &known, old, new, stamp, expected, &mut report);
    }
    report
}

/// One ES-DE system: its name (the name of its gamelist and media folders)
/// and a ROM folder ES-DE reads its games from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EsDeSystem {
    pub name: String,
    pub folder: PathBuf,
}

fn plain_name(name: &str) -> bool {
    let path = Path::new(name);
    !name.is_empty()
        && path.components().count() == 1
        && matches!(
            path.components().next(),
            Some(std::path::Component::Normal(_))
        )
}

/// The ES-DE systems that can hold games under `roots`, from ES-DE's own
/// configuration and EmuWiz's existing identities, never guessed:
/// 1. ES-DE's `custom_systems/es_systems.xml` (`%ROMPATH%` read as each ROM
///    folder), so a system kept in a folder of another name (`Nintendo
///    Entertainment System` for `nes`) is found where ES-DE reads it;
/// 2. each system ES-DE keeps a gamelist folder for, and each system in
///    EmuWiz's reviewed ES-DE system table, at ES-DE's default place,
///    `<ROM folder>/<name>`, unless the custom file already set it.
pub fn es_de_systems(es_de_root: &Path, roots: &[PathBuf]) -> Vec<EsDeSystem> {
    let home = es_de_root.parent().unwrap_or(es_de_root);
    let mut found = BTreeSet::new();
    let mut configured = BTreeSet::new();
    for system in crate::emulator_environment::es_de::custom_systems_in(es_de_root, home) {
        let (Some(name), Some(raw)) = (system.name, system.rom_path_raw) else {
            continue;
        };
        if !plain_name(&name) {
            continue;
        }
        let raw = raw.trim().trim_end_matches('/');
        let folders: Vec<PathBuf> = if let Some(rest) = raw.strip_prefix("%ROMPATH%") {
            let rest = rest.trim_start_matches('/');
            if rest.contains('%') {
                continue;
            }
            roots.iter().map(|root| root.join(rest)).collect()
        } else if let Some(rest) = raw.strip_prefix("~/") {
            vec![home.join(rest)]
        } else if Path::new(raw).is_absolute() && !raw.contains('%') {
            vec![PathBuf::from(raw)]
        } else {
            continue;
        };
        configured.insert(name.clone());
        for folder in folders {
            found.insert(EsDeSystem {
                name: name.clone(),
                folder,
            });
        }
    }
    let mut kept: Vec<String> = std::fs::read_dir(es_de_root.join("gamelists"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    kept.sort();
    kept.truncate(MAX_SYSTEM_DIRECTORIES);
    let reviewed = crate::launch::es_de_export::ES_DE_SYSTEM_MAP
        .iter()
        .map(|mapping| mapping.es_de_system.to_string());
    for name in kept.into_iter().chain(reviewed) {
        if plain_name(&name) && !configured.contains(&name) {
            for root in roots {
                found.insert(EsDeSystem {
                    folder: root.join(&name),
                    name: name.clone(),
                });
            }
        }
    }
    found.into_iter().collect()
}

/// The system whose ROM folder holds `path` (the deepest such folder) and
/// the path inside it; `Err` when two systems read that same folder.
pub fn system_of<'a>(
    systems: &'a [EsDeSystem],
    path: &Path,
) -> Result<Option<(&'a EsDeSystem, PathBuf)>, String> {
    let holding: Vec<(&EsDeSystem, PathBuf)> = systems
        .iter()
        .filter_map(|system| {
            let inside = path.strip_prefix(&system.folder).ok()?;
            (!inside.as_os_str().is_empty()).then(|| (system, inside.to_path_buf()))
        })
        .collect();
    let Some(depth) = holding
        .iter()
        .map(|(system, _)| system.folder.components().count())
        .max()
    else {
        return Ok(None);
    };
    let deepest: Vec<_> = holding
        .into_iter()
        .filter(|(system, _)| system.folder.components().count() == depth)
        .collect();
    let names: BTreeSet<&str> = deepest.iter().map(|(s, _)| s.name.as_str()).collect();
    if names.len() > 1 {
        return Err(format!(
            "ES-DE reads {} as more than one system ({}), so it was left as it was",
            deepest[0].0.folder.display(),
            names.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    Ok(deepest.into_iter().next())
}

/// Why ES-DE cannot follow a game into `folder`, naming where ES-DE reads
/// that platform's games when EmuWiz's identities know it.
fn not_read_by_es_de(folder: &Path, systems: &[EsDeSystem]) -> String {
    match es_de_alternative(systems, folder) {
        Some((fullname, system)) => format!(
            "ES-DE does not read games from {}: it reads {fullname} games from {} (or from the folder its custom systems file names)",
            folder.display(),
            system.display()
        ),
        None => format!("ES-DE does not read games from {}", folder.display()),
    }
}

/// For a game folder ES-DE does not read, the folder beside it where ES-DE
/// reads that platform's games (with ES-DE's name for the platform), found
/// through EmuWiz's platform identities and the systems ES-DE reads. `None`
/// when ES-DE reads `folder`, or the platform or its ES-DE system is unknown.
pub fn es_de_alternative(systems: &[EsDeSystem], folder: &Path) -> Option<(&'static str, PathBuf)> {
    if systems.iter().any(|system| system.folder == folder) {
        return None;
    }
    folder
        .file_name()
        .and_then(|name| crate::platform::detect::platform_for_folder_name(&name.to_string_lossy()))
        .and_then(|platform| crate::launch::es_de_export::es_de_system_for_platform(platform.id))
        .and_then(|mapping| {
            systems
                .iter()
                .find(|s| s.name == mapping.es_de_system && s.folder.parent() == folder.parent())
                .map(|s| (mapping.es_de_fullname, s.folder.clone()))
        })
}

/// A move that crosses ES-DE systems: the old and new systems and the path
/// inside the new one. `Ok(None)` when the game stays in its system or was
/// never in one; `Err` (why) when it left a system for a folder ES-DE does
/// not read, or a folder is ambiguous.
pub fn cross_system<'a>(
    systems: &'a [EsDeSystem],
    old: &Path,
    new: &Path,
) -> Result<Option<(&'a EsDeSystem, &'a EsDeSystem, PathBuf)>, String> {
    let Some((from, _)) = system_of(systems, old)? else {
        return Ok(None);
    };
    match system_of(systems, new)? {
        Some((to, inside)) if to.name != from.name => Ok(Some((from, to, inside))),
        Some(_) => Ok(None),
        None => Err(not_read_by_es_de(
            new.parent().unwrap_or(Path::new("")),
            systems,
        )),
    }
}

/// The game a gamelist `<path>` names, in a system read from `folder`.
fn game_in(folder: &Path, raw: &str) -> Option<PathBuf> {
    let name = folder.file_name()?.to_str()?;
    canonical_game_path(folder.parent()?, name, raw)
}

fn owned_by_me(file: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let owner = std::fs::symlink_metadata(file).map(|m| m.uid()).ok();
    // SAFETY: geteuid has no preconditions and cannot fail.
    owner == Some(unsafe { libc::geteuid() })
}

/// Replaces `file` (read as `first`) with `text`: only the user's own file,
/// a backup kept first, and only if it is unchanged since it was read.
/// Returns the backup.
pub(crate) fn replace_checked(
    file: &Path,
    first: &Seal,
    text: &str,
    stamp: u64,
) -> Result<PathBuf, String> {
    if !owned_by_me(file) {
        return Err("belongs to another user, so it was not changed".into());
    }
    let backup = keep_backup(file, &first.bytes, stamp)?;
    // Read again just before replacing: ES-DE or an editor may have
    // written it since.
    if seal_within(file, first.limit).ok().as_ref() != Some(first) {
        return Err(format!(
            "changed while it was being updated, so it was left as it is (the earlier version is kept as {})",
            backup.display()
        ));
    }
    crate::atomic_write_text(file, text)
        .map(|()| backup)
        .map_err(|error| format!("not rewritten: {error}"))
}

/// Creates `file` with `text`, staged and renamed in without ever replacing
/// a file that appeared meanwhile.
fn create_new(file: &Path, text: &str, stamp: u64) -> Result<(), String> {
    use crate::dat::rename_apply::noclobber::rename_noreplace;
    use std::io::Write;
    let staging = file.with_file_name(format!(
        ".gamelist.xml.emuwiz-new-{}-{stamp}",
        std::process::id()
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .and_then(|mut out| {
            out.write_all(text.as_bytes())?;
            out.sync_all()
        })
        .map_err(|e| format!("not created: {e}"))?;
    rename_noreplace(&staging, file).map_err(|error| {
        let _ = std::fs::remove_file(&staging);
        format!("not created: {error}")
    })
}

/// The whole lines an element spans, so taking it out leaves no blank line.
fn element_lines(xml: &str, (start, end): (usize, usize)) -> (usize, usize) {
    let line_start = xml[..start]
        .rfind('\n')
        .map(|at| at + 1)
        .filter(|at| xml[*at..start].trim().is_empty())
        .unwrap_or(start);
    let line_end = if xml[end..].starts_with('\n') {
        end + 1
    } else {
        end
    };
    (line_start, line_end)
}

/// A game moved to another system's folder: its entry (with all its
/// metadata) is taken out of the old system's gamelist and added to the new
/// system's, with the path re-pointed. Only into a system ES-DE already has
/// a gamelist folder for; never over an entry the new gamelist already has
/// for that path. The new system's gamelist is written first, so a stop
/// part-way leaves the entry in both, never in neither. Each changed file
/// keeps a backup; a created one is listed with no backup.
fn transfer(
    es_de_root: &Path,
    systems: &[EsDeSystem],
    old: &Path,
    new: &Path,
    stamp: u64,
    expected: Option<&BTreeMap<PathBuf, String>>,
    report: &mut RelinkReport,
) {
    let gamelists = es_de_root.join("gamelists");
    let (from_system, to_system, inside) = match cross_system(systems, old, new) {
        Ok(Some(found)) => found,
        Ok(None) => return,
        Err(why) => {
            // Only worth reporting when the old system's gamelist lists it.
            if let Ok(Some((from, _))) = system_of(systems, old) {
                let file = gamelists.join(&from.name).join("gamelist.xml");
                if read_bounded_gamelist(&file).is_ok_and(|bytes| {
                    old.file_name().is_some_and(|name| {
                        String::from_utf8_lossy(&bytes).contains(&*encode(&name.to_string_lossy()))
                    })
                }) {
                    report.skipped.push((
                        file,
                        format!("{why}, so the entry was left in {}", from.name),
                    ));
                }
            }
            return;
        }
    };
    let (from, to) = (from_system.name.as_str(), to_system.name.as_str());
    let source = gamelists.join(from).join("gamelist.xml");
    if std::fs::symlink_metadata(&source).is_err() {
        return;
    }
    let first = match seal(&source) {
        Ok(first) => first,
        Err(why) => return report.skipped.push((source, why)),
    };
    let Ok(text) = std::str::from_utf8(&first.bytes) else {
        return report.skipped.push((source, "not UTF-8 text".into()));
    };
    let Some(entries) = entry_spans(text) else {
        return report
            .skipped
            .push((source, "not well-formed XML, so it was not changed".into()));
    };
    let listed = |span: &EntrySpan| {
        decode(&text[span.path.0..span.path.1])
            .and_then(|raw| game_in(&from_system.folder, &raw))
            .is_some_and(|game| game == old)
    };
    let found: Vec<&EntrySpan> = entries.iter().filter(|span| listed(span)).collect();
    let entry = match found.as_slice() {
        [] => return,
        [one] => **one,
        _ => {
            return report.skipped.push((
                source,
                format!(
                    "lists {} more than once, so its entry was left in {from}",
                    old.display()
                ),
            ));
        }
    };
    if let Some(expected) = expected {
        let current = &text[entry.element.0..entry.element.1];
        if expected.get(old).map(String::as_str) != Some(current) {
            return report.skipped.push((
                source,
                format!(
                    "the entry for {} was changed since EmuWiz moved it (or EmuWiz did not move it), so it was left in {from}",
                    old.display()
                ),
            ));
        }
    }
    // A system ES-DE knows (above) but keeps no gamelist for yet gets its
    // folder now; the gamelist itself is created below.
    let destination_folder = gamelists.join(to);
    if !destination_folder.is_dir()
        && let Err(error) = std::fs::create_dir(&destination_folder)
    {
        return report.skipped.push((
            destination_folder,
            format!("not created ({error}), so the entry was left in {from}"),
        ));
    }
    let destination = destination_folder.join("gamelist.xml");
    let new_path = encode(&format!("./{}", inside.to_string_lossy()));
    let moved_element = format!(
        "{}{}{}",
        &text[entry.element.0..entry.path.0],
        new_path,
        &text[entry.path.1..entry.element.1]
    );
    let (cut_start, cut_end) = element_lines(text, entry.element);
    let new_source = format!("{}{}", &text[..cut_start], &text[cut_end..]);
    // The new system's gamelist, as it is now (None: there is none yet).
    let existing = match std::fs::symlink_metadata(&destination) {
        Err(_) => None,
        Ok(_) => match seal(&destination) {
            Ok(sealed) => Some(sealed),
            Err(why) => return report.skipped.push((destination, why)),
        },
    };
    let new_destination = match &existing {
        None => format!("<?xml version=\"1.0\"?>\n<gameList>\n\t{moved_element}\n</gameList>\n"),
        Some(sealed) => {
            let Ok(current) = std::str::from_utf8(&sealed.bytes) else {
                return report.skipped.push((destination, "not UTF-8 text".into()));
            };
            let Some(spans) = entry_spans(current) else {
                return report.skipped.push((
                    destination,
                    "not well-formed XML, so it was not changed".into(),
                ));
            };
            let taken = spans.iter().any(|span| {
                decode(&current[span.path.0..span.path.1])
                    .and_then(|raw| game_in(&to_system.folder, &raw))
                    .is_some_and(|game| game == new)
            });
            if taken {
                return report.skipped.push((
                    destination,
                    format!(
                        "already lists {}, so its entry and metadata were kept and the old entry was left in {from}",
                        new.display()
                    ),
                ));
            }
            let Some(close) = current.rfind("</gameList>") else {
                return report.skipped.push((
                    destination,
                    "has no </gameList>, so it was not changed".into(),
                ));
            };
            let head = current[..close].trim_end_matches([' ', '\t']);
            let newline = if head.ends_with('\n') { "" } else { "\n" };
            format!("{head}{newline}\t{moved_element}\n{}", &current[close..])
        }
    };
    if !well_formed(&new_source) || !well_formed(&new_destination) {
        return report.skipped.push((
            source,
            "the moved entry would not leave well-formed XML, so nothing was changed".into(),
        ));
    }
    // The new system first: a stop now leaves the entry in both, never lost.
    match &existing {
        None => {
            if let Err(why) = create_new(&destination, &new_destination, stamp) {
                return report.skipped.push((destination, why));
            }
            report.rewritten.push((destination, PathBuf::new()));
        }
        Some(sealed) => match replace_checked(&destination, sealed, &new_destination, stamp) {
            Ok(backup) => report.rewritten.push((destination, backup)),
            Err(why) => return report.skipped.push((destination, why)),
        },
    }
    match replace_checked(&source, &first, &new_source, stamp) {
        Ok(backup) => {
            report.items += 1;
            report.rewritten.push((source, backup));
            report
                .moved_entries
                .push((new.to_path_buf(), moved_element.clone()));
        }
        Err(why) => report.skipped.push((
            source,
            format!("{why}; the entry is now in both {from} and {to}"),
        )),
    }
}

/// One line for an outcome message, or `None` when no gamelist was involved.
pub fn summary_line(report: &RelinkReport) -> Option<String> {
    if report.retroarch_running {
        return Some(
            "ES-DE may be open, so its gamelists were not updated: they still list the previous file name. It will be finished the next time EmuWiz starts with ES-DE closed."
                .into(),
        );
    }
    let mut parts = Vec::new();
    if report.items > 0 {
        parts.push(format!(
            "{} ES-DE gamelist entr{} updated (a backup of each gamelist is kept).",
            report.items,
            if report.items == 1 { "y" } else { "ies" }
        ));
    }
    if !report.skipped.is_empty() {
        parts.push(format!(
            "{} ES-DE gamelist change{} left out: {}.",
            report.skipped.len(),
            if report.skipped.len() == 1 { "" } else { "s" },
            report
                .skipped
                .iter()
                .map(|(file, why)| format!("{} ({why})", file.display()))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

#[cfg(test)]
#[path = "es_de_gamelist_relink_tests.rs"]
mod tests;
