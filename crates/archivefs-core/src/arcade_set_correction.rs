//! Makes a MAME set playable when its files are all there but MAME cannot
//! find them, and otherwise says exactly which kind of problem it is.
//!
//! MAME finds a loose ROM by its file name only, and names change between
//! versions. The content does not: the installed MAME's own `-listxml` gives
//! each file's size, CRC32 and SHA-1, and [`search`] looks for that content in
//! the arcade folders. [`prepared`] then gives MAME a folder of correctly
//! named links. Nothing is copied, and the collection is only ever read.
//!
//! The set's own name is never guessed: only the set the file or folder is
//! already named for is corrected. A prepared folder counts only after MAME
//! itself accepts the set with it.
//!
//! Slow (it reads files and runs MAME): never call it on the GUI thread.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use crate::arcade_mame_routing::{
    ArcadeBlockReason, ArcadeMameVerdict, ArcadeProbe, ArcadeReadiness, MameMachineFacts,
    VerifyProblem, VerifyProblemKind, VerifyState, is_probe_safe_set_name, mame_query,
    parse_machine_facts, probe_arcade_set,
};
use crate::dat::limits::DatLimits;
use crate::dat::model::{DatGameEntry, ParsedDat};

mod alike;
pub mod overview;
mod places;
pub mod prepared;
pub mod rom_index;
mod search;

pub use prepared::play_folder;

/// Looking for a set's files is given up after this long.
const SEARCH_TIME: Duration = Duration::from_secs(120);
/// Searches that never came back (storage that stopped answering). No more
/// are started once this many wait.
const MAX_STUCK: usize = 2;
static STUCK: AtomicUsize = AtomicUsize::new(0);

/// What is the case for one arcade game with the installed MAME.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArcadeSetCondition {
    Ready,
    /// Playable with the folder of links EmuWiz made; nothing to do.
    Corrected,
    SharedBiosMissing,
    ParentOrDeviceMissing,
    WrongRevision,
    ChdMissing,
    Incomplete,
    /// The installed MAME has no game of this name.
    NeedsOtherMame,
    /// MAME marks the game as not working.
    NotWorking,
    /// MAME gave no usable answer.
    NotChecked,
}

impl ArcadeSetCondition {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready to play",
            Self::Corrected => "Ready to play, corrected by EmuWiz",
            Self::SharedBiosMissing => "Shared BIOS missing",
            Self::ParentOrDeviceMissing => "Parent or device files missing",
            Self::WrongRevision => "Different version of the files",
            Self::ChdMissing => "Disk image (CHD) missing",
            Self::Incomplete => "Files missing",
            Self::NeedsOtherMame => "Needs a newer MAME",
            Self::NotWorking => "Not working in this MAME yet",
            Self::NotChecked => "Not checked",
        }
    }

    pub fn playable(self) -> bool {
        matches!(self, Self::Ready | Self::Corrected)
    }
}

pub struct CorrectionRequest<'a> {
    pub executable: &'a Path,
    pub set: &'a str,
    /// The set folder or archive.
    pub set_path: &'a Path,
    pub extra_rompaths: &'a [PathBuf],
    /// The library database, beside which member hashes are kept. `None`
    /// keeps none.
    pub library: Option<&'a Path>,
    /// Where prepared folders and the file index go. `None` prepares nothing.
    pub folder: Option<&'a Path>,
    pub timeout: Duration,
    pub cancel: &'a AtomicBool,
    /// Gives MAME's place in the queue back while files are searched, which
    /// needs no MAME.
    pub slot: &'a dyn MameSlot,
}

/// A place among the MAME processes that may run at once.
pub trait MameSlot {
    fn release(&self);
    /// Waits for a place again; `false` when cancelled first.
    fn take(&self) -> bool;
}

/// For a caller that runs one check at a time.
pub struct NoSlot;

impl MameSlot for NoSlot {
    fn release(&self) {}
    fn take(&self) -> bool {
        true
    }
}

pub struct Corrected {
    /// The probe to go by: MAME's answer with the prepared folder when that
    /// made the set playable.
    pub probe: ArcadeProbe,
    pub condition: ArcadeSetCondition,
    /// Folders to add to the extra ROM paths (they are searched first, see
    /// [`crate::arcade_mame_routing::rompath_argument`]).
    pub rompaths: Vec<PathBuf>,
    /// The links the answer rests on.
    pub relied_on: Vec<PathBuf>,
    /// Files are still missing and the whole collection has not been looked
    /// through: [`rom_index::refresh`] may find them.
    pub look_further: bool,
    /// The search was stopped or took too long: "missing" is then no answer
    /// to remember.
    pub unfinished: bool,
}

/// A file MAME needs and did not accept, with its content by MAME's own data.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Wanted {
    name: String,
    size: u64,
    crc32: Option<String>,
    sha1: Option<String>,
    disk: bool,
    /// The folder it goes in: the set, or the device it belongs to.
    folder: String,
}

/// Judges a set from the probe MAME just answered, correcting it if it can.
pub fn correct_arcade_set(request: &CorrectionRequest<'_>, first: ArcadeProbe) -> Corrected {
    let simple = |probe: ArcadeProbe, condition| Corrected {
        probe,
        condition,
        rompaths: Vec::new(),
        relied_on: Vec::new(),
        look_further: false,
        unfinished: false,
    };
    if first.verdict.readiness != ArcadeReadiness::Blocked {
        return simple(first, ArcadeSetCondition::Ready);
    }
    match first.verdict.block_reason {
        Some(ArcadeBlockReason::UnknownSet) => {
            let mut probe = first;
            probe.verdict.blockers = vec![format!(
                "Your MAME has no game called {}. It needs a newer MAME, or the game was renamed in yours",
                request.set
            )];
            return simple(probe, ArcadeSetCondition::NeedsOtherMame);
        }
        Some(
            ArcadeBlockReason::CheckFailed
            | ArcadeBlockReason::MameCouldNotRun
            | ArcadeBlockReason::SetFolderNotUsable,
        )
        | None => {
            return simple(first, ArcadeSetCondition::NotChecked);
        }
        Some(ArcadeBlockReason::NotAGame | ArcadeBlockReason::ArtworkMissing) => {
            return simple(first, ArcadeSetCondition::NotWorking);
        }
        Some(_) => {}
    }
    let complete = matches!(
        first.verify.state,
        VerifyState::Good | VerifyState::BestAvailable
    );
    let (Some(facts), false) = (first.facts.clone(), complete) else {
        return simple(first, ArcadeSetCondition::NotWorking);
    };
    let Some(catalogue) = machine_data(request, request.set) else {
        let condition = plain_condition(&first);
        return simple(first, condition);
    };
    let wanted = wanted(&catalogue, &facts, &first);
    let near = near_sets(request, &facts, &wanted);
    let required = machines(&catalogue, &facts)
        .flat_map(|machine| &machine.roms)
        .filter_map(|rom| Some((rom.size_bytes?, rom.crc32.as_ref()?.to_ascii_lowercase())))
        .collect();
    request.slot.release();
    let found = find(request, &wanted, required, near);
    if !request.slot.take() {
        let mut stopped = simple(first, ArcadeSetCondition::NotChecked);
        stopped.unfinished = true;
        return stopped;
    }
    let look_further = found.look_further;

    let mut probe = first;
    let mut rompaths = Vec::new();
    let mut relied_on = Vec::new();
    if let Some(folder) = request.folder
        && !found.places.is_empty()
        && !request.cancel.load(Ordering::Relaxed)
        && let Ok(ready) = prepared::prepare(
            folder,
            request,
            &wanted,
            &found.places,
            &good_files(request, &catalogue, &wanted),
        )
    {
        let mut paths = ready.rompaths.clone();
        paths.extend(request.extra_rompaths.iter().cloned());
        let again = probe_arcade_set(
            request.executable,
            request.set,
            request.set_path,
            &paths,
            request.timeout,
            request.cancel,
        );
        let playable = again.verdict.readiness != ArcadeReadiness::Blocked;
        if !again
            .verdict
            .block_reason
            .is_some_and(ArcadeBlockReason::is_no_answer)
        {
            probe = again;
        }
        if playable {
            probe.verdict.notes.push(
                "Your files have older names. EmuWiz gives MAME the names it expects; your files are unchanged"
                    .into(),
            );
            rompaths = ready.rompaths;
            relied_on = ready.links;
        } else {
            prepared::remove(folder, request);
        }
    }
    let condition = if !rompaths.is_empty() {
        ArcadeSetCondition::Corrected
    } else {
        let condition = explain(request, &facts, &catalogue, &mut probe, &found.own_sizes);
        if let (Some(note), Some(said)) = (
            not_searched(&found.not_searched),
            probe.verdict.blockers.first_mut(),
        ) {
            said.push_str(&note);
        }
        condition
    };
    Corrected {
        probe,
        condition,
        rompaths,
        relied_on,
        look_further: look_further && !condition.playable(),
        unfinished: found.unfinished && !condition.playable(),
    }
}

/// The set's own loose files MAME accepted, by the names it asked for.
fn good_files(
    request: &CorrectionRequest<'_>,
    catalogue: &ParsedDat,
    wanted: &[Wanted],
) -> Vec<(String, PathBuf)> {
    catalogue
        .games
        .iter()
        .filter(|game| game.name == request.set)
        .flat_map(|game| &game.roms)
        .filter(|rom| plain_name(&rom.name) && !wanted.iter().any(|item| item.name == rom.name))
        .map(|rom| (rom.name.clone(), request.set_path.join(&rom.name)))
        .filter(|(_, path)| path.is_file())
        .collect()
}

/// The installed MAME's data for `name` and the devices it uses, through the
/// catalogue parser.
fn machine_data(request: &CorrectionRequest<'_>, name: &str) -> Option<ParsedDat> {
    let text = query(request, &["-listxml", name])?;
    // MAME's messages may follow on the same capture.
    let text = text.get(text.find("<?xml").or_else(|| text.find("<mame"))?..)?;
    let end = text.find("</mame>")? + "</mame>".len();
    let file = tempfile::NamedTempFile::new().ok()?;
    std::fs::write(file.path(), &text[..end]).ok()?;
    crate::dat::parsers::mame_listxml::parse_mame_listxml(file.path(), DatLimits::default())
        .ok()
        .map(|outcome| outcome.dat)
}

fn query(request: &CorrectionRequest<'_>, args: &[&str]) -> Option<String> {
    let mut all = vec![
        OsString::from("-noreadconfig"),
        OsString::from("-nowriteconfig"),
    ];
    all.extend(args.iter().map(OsString::from));
    mame_query(request.executable, &all, request.timeout, request.cancel)
}

fn facts_of(request: &CorrectionRequest<'_>, name: &str) -> Option<MameMachineFacts> {
    if !is_probe_safe_set_name(name) {
        return None;
    }
    parse_machine_facts(&query(request, &["-listxml", name])?, name).ok()?
}

/// Every content MAME did not accept. With none of the set's own files found
/// MAME lists no files, so everything the set needs is looked for.
fn wanted(catalogue: &ParsedDat, facts: &MameMachineFacts, probe: &ArcadeProbe) -> Vec<Wanted> {
    let all = probe.verify.state == VerifyState::NoOwnFiles;
    let asked = |name: &str, size: Option<u64>, disk: bool| {
        all || probe.verify.problems.iter().any(|problem| {
            problem.file == name
                && problem.is_disk == disk
                && (disk || problem.size == size)
                && needs_file(problem)
        })
    };
    let mut wanted: Vec<Wanted> = Vec::new();
    let mut add = |item: Wanted| {
        if plain_name(&item.name) && !wanted.contains(&item) {
            wanted.push(item);
        }
    };
    for machine in machines(catalogue, facts) {
        for rom in &machine.roms {
            let Some(size) = rom.size_bytes else { continue };
            let other_bios = machine.name == facts.name
                && facts
                    .alternative_bios_files
                    .iter()
                    .any(|file| file.name == rom.name && file.size == rom.size_bytes);
            if (rom.crc32.is_none() && rom.sha1.is_none())
                || rom.optional.as_deref() == Some("yes")
                || other_bios
                || !asked(&rom.name, rom.size_bytes, false)
            {
                continue;
            }
            add(Wanted {
                name: rom.name.clone(),
                size,
                crc32: rom.crc32.as_ref().map(|v| v.to_ascii_lowercase()),
                sha1: rom.sha1.as_ref().map(|v| v.to_ascii_lowercase()),
                disk: false,
                folder: machine.name.clone(),
            });
        }
        for disk in &machine.disks {
            if let (Some(name), Some(sha1)) = (&disk.name, &disk.sha1)
                && disk.optional.as_deref() != Some("yes")
                && asked(name, None, true)
            {
                add(Wanted {
                    name: name.clone(),
                    size: 0,
                    crc32: None,
                    sha1: Some(sha1.to_ascii_lowercase()),
                    disk: true,
                    folder: machine.name.clone(),
                });
            }
        }
    }
    wanted
}

/// The set itself and the devices it uses.
fn machines<'a>(
    catalogue: &'a ParsedDat,
    facts: &'a MameMachineFacts,
) -> impl Iterator<Item = &'a DatGameEntry> {
    catalogue.games.iter().filter(move |game| {
        is_probe_safe_set_name(&game.name)
            && (game.name == facts.name || game.is_device.as_deref() == Some("yes"))
    })
}

/// Whether a line MAME printed means it wants a file it does not have.
fn needs_file(problem: &VerifyProblem) -> bool {
    matches!(
        problem.kind,
        VerifyProblemKind::NotFound { .. }
            | VerifyProblemKind::IncorrectLength
            | VerifyProblemKind::IncorrectChecksum
    )
}

/// A name that is one plain component: it becomes a link's name.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.len() <= 200
        && !name.contains(['/', '\\', '\0', ';'])
}

/// Names the files may be kept under: the set, its parent, the BIOS set
/// behind them, the devices, and the other versions of the same game.
fn near_sets(
    request: &CorrectionRequest<'_>,
    facts: &MameMachineFacts,
    wanted: &[Wanted],
) -> Vec<String> {
    let mut names = vec![request.set.to_string()];
    names.extend(facts.clone_of.clone());
    names.extend(facts.rom_of.clone());
    if let Some(parent) = facts.clone_of.as_deref().and_then(|p| facts_of(request, p)) {
        names.extend(parent.rom_of);
    }
    names.extend(wanted.iter().map(|item| item.folder.clone()));
    let family = facts.clone_of.as_deref().unwrap_or(request.set);
    if let Some(list) = query(request, &["-listclones", family]) {
        for line in list.lines() {
            let mut words = line.split_whitespace();
            if let (Some(clone), Some(parent), None) = (words.next(), words.next(), words.next())
                && parent == family
            {
                names.push(clone.to_string());
            }
        }
    }
    let mut kept: Vec<String> = Vec::new();
    for name in names {
        if is_probe_safe_set_name(&name) && !kept.contains(&name) {
            kept.push(name);
        }
    }
    kept
}

/// Runs the search apart, so storage that stops answering costs one waiting
/// thread and not MAME's place in the queue.
fn find(
    request: &CorrectionRequest<'_>,
    wanted: &[Wanted],
    required: std::collections::BTreeSet<(u64, String)>,
    near: Vec<String>,
) -> search::Found {
    let gave_up = || search::Found {
        unfinished: true,
        ..Default::default()
    };
    if wanted.is_empty() {
        return search::Found::default();
    }
    if STUCK.load(Ordering::Relaxed) >= MAX_STUCK {
        return gave_up();
    }
    let mut roots: Vec<PathBuf> = request
        .set_path
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .collect();
    for extra in request.extra_rompaths {
        if !roots.contains(extra) {
            roots.push(extra.clone());
        }
    }
    let (send, receive) = std::sync::mpsc::channel();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let job = search::Search {
        wanted: wanted.to_vec(),
        required,
        near,
        own: request.set_path.to_path_buf(),
        roots,
        library: request.library.map(Path::to_path_buf),
        index: request.folder.map(rom_index::file),
        stop: stop.clone(),
    };
    let finished = std::sync::Arc::new(AtomicBool::new(false));
    let done = finished.clone();
    std::thread::spawn(move || {
        let found = search::run(&job);
        // Given up on while it waited: it is stuck no longer.
        if done.swap(true, Ordering::AcqRel) {
            STUCK.fetch_sub(1, Ordering::Relaxed);
        }
        let _ = send.send(found);
    });
    let deadline = std::time::Instant::now() + SEARCH_TIME;
    loop {
        match receive.recv_timeout(Duration::from_millis(100)) {
            Ok(found) => return found,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return gave_up();
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if request.cancel.load(Ordering::Relaxed) || std::time::Instant::now() >= deadline {
            stop.store(true, Ordering::Relaxed);
            if !finished.swap(true, Ordering::AcqRel) {
                STUCK.fetch_add(1, Ordering::Relaxed);
            }
            return gave_up();
        }
    }
}

/// The condition of a set whose data could not be looked at more closely.
fn plain_condition(probe: &ArcadeProbe) -> ArcadeSetCondition {
    match probe.verdict.block_reason {
        Some(ArcadeBlockReason::RomsWrongVersion) => ArcadeSetCondition::WrongRevision,
        Some(ArcadeBlockReason::BiosOrDeviceMissing) => ArcadeSetCondition::ParentOrDeviceMissing,
        Some(ArcadeBlockReason::NotWorking) => ArcadeSetCondition::NotWorking,
        _ => ArcadeSetCondition::Incomplete,
    }
}

fn names(files: &[&str]) -> String {
    let shown = files.iter().take(3).copied().collect::<Vec<_>>().join(", ");
    match files.len().saturating_sub(3) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// Says which arcade folders nobody looked in.
fn not_searched(folders: &[PathBuf]) -> Option<String> {
    let more = match folders.len() {
        0 => return None,
        1 => String::new(),
        all => format!(" and {} more", all - 1),
    };
    Some(format!(
        ". Not searched, because it is on network or mounted storage: {}{more}",
        folders[0].display()
    ))
}

/// Names what is still missing after the search, and replaces MAME's lines
/// with it. Every kind of problem is said; the first decides the condition.
fn explain(
    request: &CorrectionRequest<'_>,
    facts: &MameMachineFacts,
    catalogue: &ParsedDat,
    probe: &mut ArcadeProbe,
    own_sizes: &[u64],
) -> ArcadeSetCondition {
    let mut shared: Vec<(&str, Vec<&str>)> = Vec::new();
    let (mut own, mut disks, mut wrong) = (Vec::new(), Vec::new(), Vec::new());
    for problem in &probe.verify.problems {
        let file = problem.file.as_str();
        match &problem.kind {
            VerifyProblemKind::NotFound { .. }
                if facts
                    .alternative_bios_files
                    .iter()
                    .any(|other| other.name == file && other.size == problem.size) => {}
            VerifyProblemKind::NotFound { .. } if problem.is_disk => disks.push(file),
            VerifyProblemKind::NotFound {
                dependency: Some(set),
            } => match shared.iter_mut().find(|(name, _)| name == set) {
                Some((_, files)) => files.push(file),
                None => shared.push((set, vec![file])),
            },
            // The set holds an unknown file of exactly this size: another
            // version of it, not a gap.
            VerifyProblemKind::NotFound { dependency: None }
                if problem.size.is_some_and(|size| own_sizes.contains(&size)) =>
            {
                wrong.push(file);
            }
            VerifyProblemKind::NotFound { dependency: None } => own.push(file),
            VerifyProblemKind::IncorrectLength | VerifyProblemKind::IncorrectChecksum => {
                wrong.push(file);
            }
            VerifyProblemKind::NotFoundNoGoodDump | VerifyProblemKind::Other(_) => {}
        }
    }
    let nothing_found = probe.verify.state == VerifyState::NoOwnFiles;
    let mut condition = None;
    let mut said = Vec::new();
    let mut say = |found: ArcadeSetCondition, text: String| {
        condition.get_or_insert(found);
        said.push(text);
    };
    for (set, files) in &shared {
        let bios = facts_of(request, set).is_some_and(|dep| dep.is_bios);
        let (condition, kind) = if bios {
            (ArcadeSetCondition::SharedBiosMissing, "shared BIOS")
        } else {
            (
                ArcadeSetCondition::ParentOrDeviceMissing,
                "parent or device set",
            )
        };
        say(
            condition,
            format!(
                "The {kind} {set} is missing from your arcade folders: {}",
                names(files)
            ),
        );
    }
    if !disks.is_empty() {
        say(
            ArcadeSetCondition::ChdMissing,
            format!("The disk image (CHD) is missing: {}", names(&disks)),
        );
    }
    if nothing_found {
        say(
            ArcadeSetCondition::Incomplete,
            format!(
                "None of the files your MAME needs for {} are in your arcade folders",
                request.set
            ),
        );
    } else if !own.is_empty() {
        say(
            ArcadeSetCondition::Incomplete,
            format!("Files missing from your arcade folders: {}", names(&own)),
        );
    }
    if !wrong.is_empty() {
        say(
            ArcadeSetCondition::WrongRevision,
            format!(
                "Your copy has a different version of: {}. MAME needs the version it knows",
                names(&wrong)
            ),
        );
    }
    let Some(condition) = condition else {
        return plain_condition(probe);
    };
    if facts.is_preliminary() {
        let version = catalogue
            .source
            .version
            .as_deref()
            .and_then(|build| build.split_whitespace().next())
            .map(|version| format!(" ({version})"))
            .unwrap_or_default();
        said.push(format!(
            "Your MAME{version} also marks this game as not fully working"
        ));
    }
    probe.verdict = ArcadeMameVerdict {
        readiness: ArcadeReadiness::Blocked,
        block_reason: Some(match condition {
            ArcadeSetCondition::SharedBiosMissing | ArcadeSetCondition::ParentOrDeviceMissing => {
                ArcadeBlockReason::BiosOrDeviceMissing
            }
            ArcadeSetCondition::WrongRevision => ArcadeBlockReason::RomsWrongVersion,
            _ => ArcadeBlockReason::RomsIncomplete,
        }),
        blockers: vec![said.join(". ")],
        warnings: Vec::new(),
        notes: std::mem::take(&mut probe.verdict.notes),
    };
    condition
}

#[cfg(test)]
mod tests;
