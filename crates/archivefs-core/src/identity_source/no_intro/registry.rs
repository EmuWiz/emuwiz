//! Resolves the persisted DAT source registry (`crate::dat::sources`) down to
//! the No-Intro identity relevant to one platform, honestly.
//!
//! # Why this is not `dat::policy`
//!
//! [`crate::dat::policy::evaluate`] ranks already-verified candidates for
//! planning and renaming, and its source ordering is a deliberate tie-break
//! by user-assigned priority. This module answers a narrower, earlier
//! question for the evidence panel: "does exactly one enabled, platform-
//! relevant registered source identify itself as No-Intro?" It never
//! consults priority to break a tie, because doing so would be exactly the
//! planner's job, done early and silently. When more than one source
//! qualifies, that is reported as [`NoIntroSourceSelection::Ambiguous`]
//! rather than resolved.
//!
//! # Reuse
//!
//! Every DAT this module opens is opened through
//! [`super::import::import_no_intro_dat`], unchanged. A source that is
//! enabled and relevant to the platform but does not identify as No-Intro
//! (wrong ecosystem, unreadable, unparseable) is simply not a candidate here
//! - it is reported elsewhere, by DAT Sources validation.
//!
//! # Not free
//!
//! [`select_no_intro_source`] parses and hashes every candidate DAT file. It
//! must not be called on every frame or every selection change; pair it with
//! [`no_intro_selection_fingerprint`], which is cheap, to decide whether the
//! registry state this resolution depends on has actually changed.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use crate::dat::sources::{DatSourceEntry, DatSourceKind, DatSourceRegistry, discover_dat_files};

use super::import::{ImportedNoIntroSource, NoIntroImportError, import_no_intro_dat};

/// One DAT file drawn from an enabled, platform-relevant registry entry. A
/// file source contributes itself; a folder source contributes each `.dat`
/// file discovered directly inside it (never recursively - see
/// `dat::sources::validation`'s own rule for why).
struct Candidate {
    source_id: String,
    display_name: String,
    path: PathBuf,
}

fn candidates_for(entries: &[&DatSourceEntry]) -> Vec<Candidate> {
    let mut out = Vec::new();
    for entry in entries {
        match entry.kind {
            DatSourceKind::File => out.push(Candidate {
                source_id: entry.id.clone(),
                display_name: entry.display_name.clone(),
                path: entry.path.clone(),
            }),
            DatSourceKind::Folder => {
                // An unreadable or refused folder contributes no candidates
                // here; that failure is already surfaced by DAT Sources
                // validation, and is not this module's job to repeat.
                if let Ok(scan) = discover_dat_files(&entry.path) {
                    for file in scan.files {
                        out.push(Candidate {
                            source_id: entry.id.clone(),
                            display_name: entry.display_name.clone(),
                            path: file,
                        });
                    }
                }
            }
        }
    }
    out
}

/// One enabled, platform-relevant source that identified as No-Intro, kept
/// as a label (not a re-parseable handle) so an ambiguity report can name
/// every competing source without holding more than one parsed DAT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoIntroSourceLabel {
    pub source_id: String,
    pub display_name: String,
    pub artifact_path: PathBuf,
}

/// What the registry currently says about No-Intro identity for one
/// platform (or, with `platform_id: None`, globally).
#[derive(Debug, Clone)]
pub enum NoIntroSourceSelection {
    /// No enabled, platform-relevant registered source identifies itself as
    /// No-Intro. Distinct from "no sources at all are registered" - a
    /// registry full of TOSEC sources for this platform lands here too, and
    /// that is the honest answer.
    NotImported,
    /// Exactly one does. Already imported and ready to look hashes up in.
    Selected(Box<ImportedNoIntroSource>),
    /// More than one does. Never resolved to a first or a "best" one - see
    /// the module's own doc comment for why.
    Ambiguous(Vec<NoIntroSourceLabel>),
}

/// Resolves the enabled, platform-relevant registered DAT sources to their
/// No-Intro identity, or the honest absence/ambiguity of one.
///
/// Performs file I/O, parsing, and hashing for every candidate - this is not
/// a UI-thread-safe operation to call unconditionally. Callers should gate
/// repeat calls behind [`no_intro_selection_fingerprint`] (the GUI's
/// `selected_evidence_no_intro` cache does exactly this).
pub fn select_no_intro_source(
    registry: &DatSourceRegistry,
    platform_id: Option<&str>,
) -> NoIntroSourceSelection {
    let matches = load_no_intro_sources(registry, platform_id);

    match matches.len() {
        0 => NoIntroSourceSelection::NotImported,
        1 => {
            let (_, imported) = matches.into_iter().next().expect("length checked above");
            NoIntroSourceSelection::Selected(Box::new(imported))
        }
        _ => {
            let mut labels: Vec<NoIntroSourceLabel> =
                matches.into_iter().map(|(label, _)| label).collect();
            labels.sort_by(|a, b| {
                a.source_id
                    .cmp(&b.source_id)
                    .then_with(|| a.artifact_path.cmp(&b.artifact_path))
            });
            NoIntroSourceSelection::Ambiguous(labels)
        }
    }
}

/// Loads every relevant No-Intro source without selecting a winner. This is
/// used by selected-file verification, where source provenance and genuine
/// disagreement must survive the lookup.
pub fn load_no_intro_sources(
    registry: &DatSourceRegistry,
    platform_id: Option<&str>,
) -> Vec<(NoIntroSourceLabel, ImportedNoIntroSource)> {
    let entries = match platform_id {
        Some(id) => registry.sorted_enabled_for_platform(id),
        None => registry.sorted_enabled(),
    };
    // An unassigned catalogue applies to every system, so without this each
    // new system re-parsed every unassigned DAT in the registry (about 25 s
    // per system for a 450-DAT No-Intro pack). Its last validated header,
    // read without opening the DAT, already says which system it lists; only
    // a catalogue whose unchanged header names other systems is skipped.
    let entries: Vec<&DatSourceEntry> = match platform_id {
        Some(id) => entries
            .into_iter()
            .filter(|entry| entry.platform.is_some() || !header_names_other_systems(entry, id))
            .collect(),
        None => entries,
    };
    let mut matches = Vec::new();
    for candidate in candidates_for(&entries) {
        let observed = file_observation(&candidate.path);
        if observed.as_ref().is_some_and(|key| {
            not_no_intro_memo()
                .lock()
                .is_ok_and(|memo| memo.contains(key))
        }) {
            continue;
        }
        match import_no_intro_dat(&candidate.path) {
            Ok(imported) => matches.push((
                NoIntroSourceLabel {
                    source_id: candidate.source_id,
                    display_name: candidate.display_name,
                    artifact_path: candidate.path,
                },
                imported,
            )),
            Err(NoIntroImportError::NotNoIntro { .. }) => {
                // The same unchanged file always gives the same answer; a
                // TOSEC, Redump or MAME catalogue was otherwise hashed and
                // fully parsed again on every selected system (~100 MB here).
                if let Some(key) = observed
                    && let Ok(mut memo) = not_no_intro_memo().lock()
                {
                    if memo.len() >= 4096 {
                        memo.clear();
                    }
                    memo.insert(key);
                }
            }
            Err(NoIntroImportError::Io { .. }) | Err(NoIntroImportError::Parse(_)) => {}
        }
    }
    matches.sort_by(|(a, _), (b, _)| {
        a.source_id
            .cmp(&b.source_id)
            .then_with(|| a.artifact_path.cmp(&b.artifact_path))
    });
    matches
}

type FileObservation = (PathBuf, u64, u128);

/// (path, size, mtime) of a regular file, or `None` when it cannot be read.
fn file_observation(path: &std::path::Path) -> Option<FileObservation> {
    let metadata = std::fs::metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    let mtime = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((path.to_path_buf(), metadata.len(), mtime))
}

/// Files already found not to be No-Intro catalogues, per process.
fn not_no_intro_memo() -> &'static std::sync::Mutex<std::collections::HashSet<FileObservation>> {
    static MEMO: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<FileObservation>>> =
        std::sync::OnceLock::new();
    MEMO.get_or_init(Default::default)
}

/// The `origin` the No-Intro pack import writes for each catalogue.
const PACK_IMPORT_ORIGIN: &str = "browser-assisted No-Intro pack import";

/// Separates a pack catalogue's system name from its release label when two
/// catalogues of one pack share a system name (for example a dated release and
/// a numbered release of the same system). Everything before it is the
/// catalogue's own header name.
const VERSION_SEPARATOR: &str = " \u{b7} release ";

/// The registry name for a catalogue imported from a No-Intro pack. When the
/// pack holds more than one catalogue for the same system, the release label
/// is appended so the entries can be told apart in the list.
pub fn pack_catalogue_display_name(
    system_name: &str,
    upstream_version: Option<&str>,
    shares_name_with_another: bool,
) -> String {
    match upstream_version.filter(|v| shares_name_with_another && !v.trim().is_empty()) {
        Some(version) => format!("No-Intro: {system_name}{VERSION_SEPARATOR}{version}"),
        None => format!("No-Intro: {system_name}"),
    }
}

/// Carries what the person decided about a pack catalogue over to `entry`, the
/// same catalogue from a newly imported pack: the system they chose (or one
/// saved with no record of who set it), that they undid or cleared one, and
/// that they switched it off. `replaced` are the pack entries being replaced;
/// `left_off` are the ids EmuWiz left off by itself, which is no decision.
///
/// The same catalogue is the one with the same registry name, otherwise the
/// one with the same system name (its release label may differ). When several
/// fit and they were set differently, nothing is carried over on a guess.
/// Systems set from a recognised header are not carried over: the new file's
/// own header decides those again.
pub fn carry_over_pack_choices(
    entry: &mut DatSourceEntry,
    replaced: &[DatSourceEntry],
    left_off: &std::collections::BTreeSet<String>,
) {
    use crate::dat::sources::PlatformProvenance;
    let mut same: Vec<&DatSourceEntry> = replaced
        .iter()
        .filter(|old| old.display_name == entry.display_name)
        .collect();
    if same.is_empty() {
        let system = system_name_of(&entry.display_name);
        same = replaced
            .iter()
            .filter(|old| system_name_of(&old.display_name) == system)
            .collect();
    }
    let choice = |old: &DatSourceEntry| {
        let kept = matches!(
            old.platform_provenance(),
            PlatformProvenance::ChosenByPerson | PlatformProvenance::Unrecorded
        );
        (
            old.platform.clone().filter(|_| kept),
            old.platform_provenance() == PlatformProvenance::ChosenByPerson,
            old.automatic_system_declined,
        )
    };
    let switched_off = |old: &DatSourceEntry| !old.enabled && !left_off.contains(&old.id);
    let Some((first, rest)) = same.split_first() else {
        return;
    };
    if rest.iter().all(|old| choice(old) == choice(first)) {
        let (platform, by_person, declined) = choice(first);
        entry.platform = platform;
        entry.platform_chosen_by_person = by_person;
        entry.platform_from_suggestion = false;
        entry.automatic_system_declined = declined;
    }
    if same.iter().all(|old| switched_off(old)) {
        entry.enabled = false;
    }
}

/// Whether a pack catalogue belongs to a system the library holds. Only a
/// catalogue recognised as being for a system the library does NOT hold is
/// unwanted: an unrecognised or multi-system one, or an empty library, always
/// counts as wanted, so nothing is ever left off on a guess.
pub fn pack_catalogue_wanted(
    display_name: &str,
    owned: &std::collections::BTreeSet<String>,
) -> bool {
    use crate::dat::catalogue_recognition::{
        CatalogueRecognition as R, recognise_catalogue, same_platform,
    };
    if owned.is_empty() {
        return true;
    }
    let Some(name) = display_name.strip_prefix("No-Intro: ") else {
        return true;
    };
    let held = |platform: &str| {
        owned.iter().any(|id| {
            let id = crate::canonical_platform_for_alias(id).unwrap_or(id.as_str());
            same_platform(platform, id)
        })
    };
    match recognise_catalogue(Some(system_name_of(name)), None) {
        R::Games { platform } | R::Extras { platform, .. } | R::NeedsReview { platform, .. } => {
            held(platform)
        }
        R::Ambiguous { platforms } => platforms.iter().any(|platform| held(platform)),
        R::NotGames { .. } | R::SeveralSystems | R::NotRecognised { .. } | R::NoName => true,
    }
}

/// Switches on, in the saved catalogue list, every pack catalogue that was
/// left off only because its system was not in the library, once the library
/// holds that system. `inactive` is the list of ids that were left off this
/// way; a catalogue the person switched off themselves is never in it and is
/// never switched on here. Returns how many were switched on.
pub fn reactivate_owned_pack_catalogues(
    registry_path: &std::path::Path,
    inactive: &mut std::collections::BTreeSet<String>,
    owned: &std::collections::BTreeSet<String>,
) -> crate::Result<usize> {
    use crate::dat::catalogue_import;
    if inactive.is_empty() || !registry_path.exists() {
        return Ok(0);
    }
    let (mut config, revision) =
        crate::dat::sources::load_dat_sources_config_with_revision(registry_path)?;
    let mut switched = 0;
    if let Some(list) = config.sources.as_mut() {
        for entry in list.iter_mut() {
            if inactive.contains(&entry.id)
                && entry.enabled == Some(false)
                && match entry.origin.as_deref() {
                    Some(PACK_IMPORT_ORIGIN) => pack_catalogue_wanted(&entry.display_name, owned),
                    Some(origin) if origin.starts_with(catalogue_import::IMPORT_ORIGIN) => {
                        catalogue_import::wanted_by_name(&entry.display_name, owned)
                    }
                    _ => false,
                }
            {
                entry.enabled = Some(true);
                switched += 1;
            }
        }
        // Gone entries and switched-on ones leave the list.
        let live: std::collections::BTreeSet<&str> =
            list.iter().map(|entry| entry.id.as_str()).collect();
        let kept: std::collections::BTreeSet<String> = inactive
            .iter()
            .filter(|id| {
                live.contains(id.as_str())
                    && list
                        .iter()
                        .any(|e| e.id == **id && e.enabled == Some(false))
            })
            .cloned()
            .collect();
        *inactive = kept;
    }
    if switched > 0 {
        crate::dat::sources::save_dat_sources_config_if_unchanged(
            registry_path,
            &revision,
            &config,
        )
        .map_err(|error| crate::ArchiveFsError::Config(format!("{error:?}")))?;
    }
    Ok(switched)
}

/// The catalogue's own header system name inside a registry name made by
/// [`pack_catalogue_display_name`] (without the "No-Intro: " prefix).
fn system_name_of(registry_suffix: &str) -> &str {
    registry_suffix
        .split_once(VERSION_SEPARATOR)
        .map_or(registry_suffix, |(system, _)| system)
}

/// True only when this file catalogue's recorded, still-current header names
/// one or more systems and none of them is `platform_id`. Anything unchecked,
/// changed, unrecognised or multi-system is kept (never skipped on a guess).
fn header_names_other_systems(entry: &DatSourceEntry, platform_id: &str) -> bool {
    use crate::dat::catalogue_recognition::{CatalogueRecognition as R, same_platform};
    use crate::dat::sources::recognition::{RecognitionState, recognition_state};
    let wanted = crate::canonical_platform_for_alias(platform_id).unwrap_or(platform_id);
    let recognition = match recognition_state(entry) {
        RecognitionState::Recognised(recognition) => recognition,
        // A pack-imported catalogue is named "No-Intro: <its own header
        // system name>" at import. That name is used only while the file is
        // still exactly the one validated then (same size and mtime).
        RecognitionState::NotChecked
            if entry.kind == DatSourceKind::File
                && entry.origin.as_deref() == Some(PACK_IMPORT_ORIGIN)
                && entry.health.observed_size_bytes.is_some()
                && entry.path.is_file()
                && !entry.health.is_stale_for(&entry.path, entry.kind) =>
        {
            let Some(name) = entry.display_name.strip_prefix("No-Intro: ") else {
                return false;
            };
            crate::dat::catalogue_recognition::recognise_catalogue(Some(system_name_of(name)), None)
        }
        _ => return false,
    };
    match recognition {
        R::Games { platform } | R::Extras { platform, .. } | R::NeedsReview { platform, .. } => {
            !same_platform(platform, wanted)
        }
        R::Ambiguous { platforms } => !platforms.iter().any(|p| same_platform(p, wanted)),
        R::NotGames { .. } => true,
        R::SeveralSystems | R::NotRecognised { .. } | R::NoName => false,
    }
}

/// A cheap fingerprint of exactly the registry state
/// [`select_no_intro_source`] depends on for `platform_id`: which entries are
/// enabled and relevant, their kind, path and platform assignment, and (best
/// effort, for change detection only) the on-disk size/mtime of a file
/// source or the mtime of a folder source's directory entry.
///
/// Two calls with an equal fingerprint are expected to resolve identically
/// without re-parsing anything. This is a change-detection heuristic, not a
/// content hash: editing a file *inside* an already-registered folder
/// without changing the folder's own mtime (some tools preserve it) will not
/// be caught here. It is caught the next time the process reads the
/// directory listing for an unrelated reason, and by an explicit
/// "Validate"/reload in DAT Sources, which always re-parses.
pub fn no_intro_selection_fingerprint(
    registry: &DatSourceRegistry,
    platform_id: Option<&str>,
) -> u64 {
    let entries = match platform_id {
        Some(id) => registry.sorted_enabled_for_platform(id),
        None => registry.sorted_enabled(),
    };

    let mut hasher = DefaultHasher::new();
    platform_id.hash(&mut hasher);
    entries.len().hash(&mut hasher);
    for entry in entries {
        entry.id.hash(&mut hasher);
        entry.path.hash(&mut hasher);
        matches!(entry.kind, DatSourceKind::Folder).hash(&mut hasher);
        entry.platform.hash(&mut hasher);
        match std::fs::metadata(&entry.path) {
            Ok(metadata) => {
                metadata.len().hash(&mut hasher);
                match metadata.modified() {
                    Ok(modified) => modified.hash(&mut hasher),
                    Err(_) => "unknown-mtime".hash(&mut hasher),
                }
            }
            Err(_) => "unreadable".hash(&mut hasher),
        }
    }
    hasher.finish()
}

#[cfg(test)]
mod pack_name_tests {
    use super::*;

    #[test]
    fn only_a_catalogue_recognised_for_a_system_the_library_lacks_is_unwanted() {
        let owned: std::collections::BTreeSet<String> = ["Apple II".to_string()].into();
        assert!(pack_catalogue_wanted("No-Intro: Apple - II (WOZ)", &owned));
        assert!(!pack_catalogue_wanted(
            "No-Intro: Sony - PlayStation",
            &owned
        ));
        // Unrecognised names and an empty library never switch anything off.
        assert!(pack_catalogue_wanted(
            "No-Intro: Totally Unknown Thing",
            &owned
        ));
        assert!(pack_catalogue_wanted(
            "No-Intro: Sony - PlayStation",
            &std::collections::BTreeSet::new()
        ));
    }

    #[test]
    fn same_system_catalogues_get_their_release_label_and_still_recognise() {
        assert_eq!(
            pack_catalogue_display_name("Commodore - Amiga", Some("20260817-003537"), false),
            "No-Intro: Commodore - Amiga"
        );
        let a = pack_catalogue_display_name("Commodore - Amiga", Some("20260817-003537"), true);
        let b = pack_catalogue_display_name("Commodore - Amiga", Some("#3157 + x072"), true);
        assert_ne!(a, b);
        assert_eq!(
            system_name_of(a.strip_prefix("No-Intro: ").unwrap()),
            "Commodore - Amiga"
        );
        assert_eq!(
            system_name_of(b.strip_prefix("No-Intro: ").unwrap()),
            "Commodore - Amiga"
        );
        // No label to add: the plain name is kept.
        assert_eq!(
            pack_catalogue_display_name("Commodore - Amiga", None, true),
            "No-Intro: Commodore - Amiga"
        );
    }
}
