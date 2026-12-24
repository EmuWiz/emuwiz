//! Reads what grouping needs. Nothing is written and nothing is hashed. No game
//! file is opened; of a zip that holds a set's files, only its list of entries is read.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::arcade::{Holdings, InstalledMame, Recorded, SetFiles, parse_sha1};
use super::{ArcadeSet, ArcadeSetFile, Catalogue, Evidence};
use crate::bounded_paths::PathGate;
use crate::dat::configured_catalogues::ConfiguredCatalogue;
use crate::dat::dependency::DependencyState;
use crate::dat::identity::{DatPlatformIdentity, dat_platform_from_catalogue_names};
use crate::dat::model::DatEcosystem;
use crate::dat::set::SetState;
use crate::{Database, Result};

/// TOSEC publishes no links between releases, so its catalogues are not read.
fn publishes_links(catalogue: &ConfiguredCatalogue) -> bool {
    !catalogue
        .display_name
        .to_ascii_uppercase()
        .contains("TOSEC")
}

/// Longest the file lookups may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest to wait for earlier lookups that were given up.
const EARLIER_WAIT: Duration = Duration::from_secs(3);
/// Lookups that were given up and have not come back: no second thread is left
/// waiting on storage that does not answer.
static EARLIER: std::sync::LazyLock<Arc<AtomicBool>> = std::sync::LazyLock::new(Default::default);

/// The MAME EmuWiz launches, and what decides where it would look.
#[derive(Debug, Clone, Default)]
pub struct MameSetup {
    pub executable: PathBuf,
    /// The extra ROM folders the user set, as written: checked here.
    pub extras: Vec<PathBuf>,
    /// The library's arcade files.
    pub files: HashMap<i64, MameFile>,
}

#[derive(Debug, Clone)]
pub struct MameFile {
    pub path: PathBuf,
    /// An extracted set folder: the only kind launched with the extra folders.
    pub is_folder: bool,
}

impl MameFile {
    /// Where MAME is told to look when this file is launched. The file's own
    /// folder, then the extra ones, as `rompath_argument` has it.
    pub(super) fn roots(&self, extras: &[PathBuf]) -> Vec<PathBuf> {
        let named = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(crate::arcade_mame_routing::is_probe_safe_set_name);
        let mut roots: Vec<PathBuf> = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .into_iter()
            .collect();
        if self.is_folder && named {
            for extra in extras {
                if !roots.contains(extra) {
                    roots.push(extra.clone());
                }
            }
        }
        roots
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unfinished {
    Stopped,
    Late,
    NoAnswer,
}

/// Every file's check, or none: half a check would rank the rest of a family on
/// nothing.
pub(super) fn check_sets<'s, T>(
    sets: impl Iterator<Item = (i64, &'s str)>,
    deadline: Instant,
    cancelled: &(dyn Fn() -> bool + '_),
    mut check: impl FnMut(i64, &str) -> Option<T>,
) -> std::result::Result<HashMap<i64, T>, Unfinished> {
    let mut checks = HashMap::new();
    for (id, set) in sets {
        if cancelled() {
            return Err(Unfinished::Stopped);
        }
        if Instant::now() >= deadline {
            return Err(Unfinished::Late);
        }
        checks.insert(id, check(id, set).ok_or(Unfinished::NoAnswer)?);
    }
    Ok(checks)
}

/// Does `work` on a thread of its own. Whatever storage it waits on, the answer
/// is given up at the deadline or when asked to stop; `work` is told by its flag.
pub(super) fn apart<T: Send + 'static>(
    earlier: &Arc<AtomicBool>,
    wait: Duration,
    deadline: Instant,
    cancelled: &(dyn Fn() -> bool + '_),
    work: impl FnOnce(&AtomicBool) -> std::result::Result<T, Unfinished> + Send + 'static,
) -> std::result::Result<T, Unfinished> {
    const STEP: Duration = Duration::from_millis(20);
    struct Done(Arc<AtomicBool>);
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let until = (Instant::now() + wait).min(deadline);
    while earlier
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        if cancelled() {
            return Err(Unfinished::Stopped);
        }
        if Instant::now() >= until {
            return Err(Unfinished::NoAnswer);
        }
        std::thread::sleep(STEP);
    }
    let done = Done(earlier.clone());
    let stop = Arc::new(AtomicBool::new(false));
    let (sender, receiver) = channel();
    let told = stop.clone();
    let spawned = std::thread::Builder::new()
        .name("arcade-checks".into())
        .spawn(move || {
            let _done = done;
            let _ = sender.send(work(&told));
        });
    if spawned.is_err() {
        return Err(Unfinished::NoAnswer);
    }
    loop {
        match receiver.recv_timeout(STEP) {
            Ok(answer) => return answer,
            Err(RecvTimeoutError::Disconnected) => return Err(Unfinished::NoAnswer),
            Err(RecvTimeoutError::Timeout) => {}
        }
        let given_up = if cancelled() {
            Unfinished::Stopped
        } else if Instant::now() >= deadline {
            Unfinished::Late
        } else {
            continue;
        };
        stop.store(true, Ordering::Relaxed);
        return Err(given_up);
    }
}

/// The recorded checksums of sets that are in the library now, in one known
/// place, under the name MAME looks for.
pub(super) fn recorded_sets(
    mut observed: HashMap<String, SetFiles>,
    places: HashMap<String, Option<PathBuf>>,
    held: &HashSet<&str>,
) -> HashMap<String, Recorded> {
    places
        .into_iter()
        .filter(|(set, _)| held.contains(set.as_str()))
        .filter_map(|(set, place)| {
            let place = place?;
            let name = place.file_name()?.to_str()?;
            let found = [set.clone(), format!("{set}.zip"), format!("{set}.7z")]
                .iter()
                .any(|wanted| wanted == name);
            let folder = place.parent().filter(|_| found)?.to_path_buf();
            let files = observed.remove(&set)?;
            Some((set, Recorded { folder, files }))
        })
        .collect()
}

/// The checks of `files`, given as id and set.
pub(super) fn arcade_checks(
    installed: &InstalledMame,
    recorded: &HashMap<String, Recorded>,
    setup: &MameSetup,
    files: &[(i64, String)],
    gate: &PathGate,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> std::result::Result<HashMap<i64, super::arcade::ArcadeCheck>, Unfinished> {
    let mut extras = Vec::new();
    for extra in &setup.extras {
        if cancelled() {
            return Err(Unfinished::Stopped);
        }
        let path = extra.clone();
        let valid = gate
            .ask(extra, move || {
                crate::arcade_mame_routing::validate_extra_rompath(&path).ok()
            })
            .ok_or(Unfinished::NoAnswer)?;
        if let Some(path) = valid.filter(|path| !extras.contains(path)) {
            extras.push(path);
        }
    }
    let holdings = Holdings::new(recorded, gate);
    check_sets(
        files
            .iter()
            // One the library does not list has no known launch: not checked.
            .filter(|(id, _)| setup.files.contains_key(id))
            .map(|(id, set)| (*id, set.as_str())),
        deadline,
        cancelled,
        |id, set| installed.check_set(set, &setup.files[&id].roots(&extras), &holdings),
    )
}

/// Reads the catalogues the verified files point at, and MAME's own data.
/// `cancelled` is asked between catalogues.
pub fn load_evidence(
    database: &Path,
    sources: &HashMap<String, ConfiguredCatalogue>,
    wanted: &HashSet<String>,
    mame: Option<&MameSetup>,
    missing: &HashSet<i64>,
    cancelled: &(dyn Fn() -> bool + '_),
) -> Result<Evidence> {
    let mut evidence = Evidence::default();
    let mut wanted: Vec<&String> = wanted.iter().collect();
    wanted.sort();
    for id in wanted {
        if cancelled() {
            return Ok(evidence);
        }
        let Some(source) = sources.get(id).filter(|source| publishes_links(source)) else {
            continue;
        };
        match crate::dat::parsers::parse_dat_file(&source.path, Default::default()) {
            Ok(outcome) => {
                if matches!(
                    outcome.dat.source.ecosystem,
                    DatEcosystem::Tosec | DatEcosystem::MAMEArcade | DatEcosystem::MAMESoftwareList
                ) {
                    continue;
                }
                let name = outcome
                    .dat
                    .source
                    .name
                    .clone()
                    .unwrap_or_else(|| source.display_name.clone());
                evidence
                    .catalogues
                    .insert(id.clone(), Catalogue::from_games(name, &outcome.dat.games));
            }
            Err(error) => evidence.notes.push(format!(
                "{} could not be read, so its games are not grouped: {error}",
                source.display_name
            )),
        }
    }
    if cancelled() {
        return Ok(evidence);
    }
    let database = Database::open_read_only(database)?;
    let mut conflicting = HashSet::new();
    for (state, complete) in [(SetState::Complete, true), (SetState::Incomplete, false)] {
        for result in database.set_audit_results_by_state(&state)? {
            let Some(archive) = result.archive_id else {
                continue;
            };
            if result.stale || result.ecosystem != Some(DatEcosystem::MAMEArcade) {
                continue;
            }
            let file = ArcadeSetFile {
                set_name: result.game_name,
                complete,
                dependencies: match result.dependency_state {
                    DependencyState::Satisfied | DependencyState::NotApplicable => Some(true),
                    DependencyState::NotEvaluated
                    | DependencyState::EvidenceUnavailable
                    | DependencyState::Ambiguous => None,
                    _ => Some(false),
                },
            };
            // Two audits that name different sets settle nothing.
            match evidence.arcade_files.get(&archive) {
                Some(existing) if *existing != file => {
                    conflicting.insert(archive);
                }
                _ => {
                    evidence.arcade_files.insert(archive, file);
                }
            }
        }
    }
    for archive in conflicting {
        evidence.arcade_files.remove(&archive);
    }
    if !evidence.arcade_files.is_empty() {
        let (sets, observed) = database.arcade_edition_sets()?;
        evidence.arcade_sets = sets;
        if let Some(setup) = mame {
            match InstalledMame::query(&setup.executable, cancelled) {
                Ok(installed) => {
                    // Only sets the library holds now can provide a file, and
                    // only they are checked.
                    let here = || {
                        evidence
                            .arcade_files
                            .iter()
                            .filter(|(id, _)| !missing.contains(id))
                    };
                    let held = here().map(|(_, file)| file.set_name.as_str()).collect();
                    let recorded =
                        recorded_sets(observed, database.audited_set_places()?, &held);
                    let files: Vec<_> = here()
                        .map(|(id, file)| (*id, file.set_name.clone()))
                        .collect();
                    let deadline = Instant::now() + CHECK_TIMEOUT;
                    let setup = setup.clone();
                    let version = installed.version.clone();
                    let checks = apart(&EARLIER, EARLIER_WAIT, deadline, cancelled, move |stop| {
                        arcade_checks(
                            &installed,
                            &recorded,
                            &setup,
                            &files,
                            &PathGate::with_budget(CHECK_TIMEOUT),
                            deadline,
                            &|| stop.load(Ordering::Relaxed),
                        )
                    });
                    match checks {
                        Ok(checks) => {
                            evidence.arcade_checks = checks;
                            evidence.installed_mame = Some(version);
                        }
                        Err(Unfinished::Stopped) => return Ok(evidence),
                        Err(Unfinished::NoAnswer) => evidence.notes.push("Storage with arcade files did not answer, so arcade versions are ranked by the catalogue's completeness only.".into()),
                        Err(Unfinished::Late) => evidence.notes.push("Checking arcade files against the installed MAME took too long, so arcade versions are ranked by the catalogue's completeness only.".into()),
                    }
                }
                Err(error) => evidence.notes.push(format!(
                    "The installed MAME could not be checked, so arcade versions are ranked by the catalogue's completeness only: {error}"
                )),
            }
        }
    }
    Ok(evidence)
}

/// Longest reading catalogues for names may take.
const NAMES_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// The installed catalogues that link releases, by the systems in `platforms`
/// their own headers name. Only their entry names and links are used, and
/// only to suggest. `None` when asked to stop; whole or with a note otherwise.
pub fn load_name_catalogues(
    sources: &HashMap<String, ConfiguredCatalogue>,
    platforms: &HashSet<String>,
    notes: &mut Vec<String>,
    cancelled: &(dyn Fn() -> bool + '_),
) -> Option<HashMap<String, Vec<Catalogue>>> {
    let deadline = std::time::Instant::now() + NAMES_TIMEOUT;
    let mut found: HashMap<String, Vec<Catalogue>> = HashMap::new();
    let mut read: HashSet<&Path> = HashSet::new();
    let mut ordered: Vec<&ConfiguredCatalogue> = sources.values().collect();
    ordered.sort_by(|left, right| left.source_id.cmp(&right.source_id));
    for source in ordered {
        if cancelled() {
            return None;
        }
        if std::time::Instant::now() >= deadline {
            notes.push(
                "Reading the catalogues took too long, so no links are suggested from their names."
                    .into(),
            );
            return Some(HashMap::new());
        }
        if !source.path.is_file() || !publishes_links(source) || !read.insert(&source.path) {
            continue;
        }
        let Some(header) = header_name(&source.path) else {
            continue;
        };
        let names = [header, source.display_name.clone()];
        let DatPlatformIdentity::Resolved { platform, .. } =
            dat_platform_from_catalogue_names(&names[..1], None)
        else {
            continue;
        };
        let systems: Vec<&String> = platforms
            .iter()
            .filter(|system| {
                **system == platform
                    || crate::platform::equivalent_platform_ids(&platform)
                        .contains(&system.as_str())
            })
            .collect();
        if systems.is_empty() || names[0].contains("TOSEC") || !says_links(&source.path) {
            continue;
        }
        let Ok(outcome) = crate::dat::parsers::parse_dat_file(&source.path, Default::default())
        else {
            continue;
        };
        if matches!(
            outcome.dat.source.ecosystem,
            DatEcosystem::Tosec
                | DatEcosystem::MAMEArcade
                | DatEcosystem::MAMESoftwareList
                | DatEcosystem::FBNeo
        ) {
            continue;
        }
        let catalogue = Catalogue::from_games(names[0].clone(), &outcome.dat.games);
        if !catalogue.links() {
            continue;
        }
        for system in systems {
            found
                .entry(system.clone())
                .or_default()
                .push(catalogue.clone());
        }
    }
    Some(found)
}

/// Whether the file names any parent at all. Most catalogues do not, and need
/// not be parsed.
fn says_links(path: &Path) -> bool {
    use std::io::Read;
    const WORD: &[u8] = b"cloneof";
    let Ok(mut file) = crate::launch::process_spawn::open_regular_file_nonblocking(path) else {
        return false;
    };
    let mut buffer = vec![0; 1 << 20];
    let mut kept = 0;
    loop {
        match file.read(&mut buffer[kept..]) {
            Ok(0) | Err(_) => return false,
            Ok(read) => {
                let end = kept + read;
                if buffer[..end].windows(WORD.len()).any(|word| word == WORD) {
                    return true;
                }
                kept = end.min(WORD.len() - 1);
                buffer.copy_within(end - kept..end, 0);
            }
        }
    }
}

/// The catalogue's own name, from the first few KB only.
fn header_name(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut head = Vec::new();
    crate::launch::process_spawn::open_regular_file_nonblocking(path)
        .ok()?
        .take(8192)
        .read_to_end(&mut head)
        .ok()?;
    let head = String::from_utf8_lossy(&head);
    let name = if let Some((_, rest)) = head.split_once("<name>") {
        rest.split_once("</name>")?.0
    } else {
        head.split_once("name \"")?.1.split_once('"')?.0
    };
    let name = name.replace("&amp;", "&");
    (!name.trim().is_empty()).then(|| name.trim().to_string())
}

/// The few facts read from one stored MAME set record.
#[derive(serde::Deserialize)]
pub(crate) struct StoredSet {
    logical_set_name: String,
    description: Option<String>,
    manufacturer: Option<String>,
    clone_of: Option<String>,
    #[serde(default)]
    is_bios: bool,
    #[serde(default)]
    is_device: bool,
    #[serde(default)]
    dat_version: String,
    #[serde(default)]
    members: Vec<StoredMember>,
}

#[derive(serde::Deserialize)]
struct StoredMember {
    name: String,
    checksum: Option<String>,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    current_name: Option<String>,
    #[serde(default)]
    observed_sha1: Option<String>,
}

impl StoredSet {
    /// The set's own files, as they were found.
    pub(crate) fn observed(&self) -> SetFiles {
        self.members
            .iter()
            .filter(|member| matches!(member.kind.as_str(), "Present" | "Extra"))
            .map(|member| {
                (
                    member.current_name.as_ref().unwrap_or(&member.name).clone(),
                    member.observed_sha1.as_deref().and_then(parse_sha1),
                )
            })
            .collect()
    }

    pub(crate) fn into_set(self) -> (String, ArcadeSet) {
        // Every member's catalogue checksum, or no anchor at all.
        let mut members: Vec<String> = self
            .members
            .iter()
            .filter_map(|member| {
                let checksum = member.checksum.as_deref()?.trim();
                (!checksum.is_empty())
                    .then(|| format!("{} {}", member.name, checksum.to_ascii_lowercase()))
            })
            .collect();
        members.sort();
        let content = (!members.is_empty() && members.len() == self.members.len()).then(|| {
            Sha256::digest(members.join("\n").as_bytes())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        });
        (
            self.logical_set_name,
            ArcadeSet {
                description: self.description,
                manufacturer: self.manufacturer,
                clone_of: self.clone_of.filter(|parent| !parent.trim().is_empty()),
                is_game: !self.is_bios && !self.is_device,
                mame_version: self.dat_version,
                content,
            },
        )
    }
}
