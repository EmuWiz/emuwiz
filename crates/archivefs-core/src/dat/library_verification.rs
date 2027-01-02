//! Bounded library verification over the existing catalogue resolver and audit engine.
//! No platform discovery, folder-walk fallback, media conversion or set-completeness claim.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use super::catalogue_selection::ResolvedCatalogue;
use super::header_match::extension_fits_kind;
use super::library_identity_projection::project_dat_audit_for_library_identity;
use super::library_identity_summary::DatVerificationState;
use super::limits::DatLimits;
use super::model::{DatEcosystem, DatPackingPolicy, ParsedDat};
use super::parsers::parse_dat_file;
use super::sources::DatSourceKind;
use super::sources::audit_cache::AuditCacheConfig;
use super::sources::audit_run::{
    DatAuditOutcome, DatAuditProgress, DatAuditRequest, run_dat_audit_with_targets,
};
use super::sources::audit_targets::{
    AuditTargets, CatalogueAuditTargets, RemoteCount, RemoteFiles, read_volume,
};
use crate::Database;
use crate::database::PersistedArchive;
use crate::safe_read::TrustedRoots;

/// Why a row has no result from one catalogue, for the three cases where
/// the catalogue was usable and the row's content simply is not in it as a
/// definitive, comparable entry: its format is not one the catalogue lists
/// (the engine never matches across formats), or it was hashed completely
/// and nothing matched but a negative is not authorised. Every other reason
/// means the content was not (fully) read or the row could not be checked.
pub const NOT_IN_CATALOGUE_FORMATS: &str =
    "Format not represented by this catalogue or unsupported container";
pub const MEMBERS_WITHOUT_RESULT: &str =
    "Archive member evidence is ambiguous, partial, weak or outside this catalogue's formats";
/// Everything that counts in an archive is in the catalogue, by exact content,
/// yet nothing in the catalogue says that this is all of one game.
/// No installed list holds any of an arcade-machine archive's files.
pub const NO_LIST_COVERS_SET: &str = "No approved list covers this set: none of its files is in the arcade list that is installed, so nothing can be confirmed. Add a list that holds it, such as a Daphne or Hypseus list.";
pub const EXACT_NOT_WHOLE: &str = "Every game file in it matches the catalogue exactly, but the catalogue cannot confirm that this is the whole game";
/// A game on network or archive-mounted storage, skipped by a check of many
/// games. It was not read: it neither failed nor is it unmatched.
pub const REMOTE_NOT_READ: &str = "On network or archive-mounted storage: skipped by a check of many games (check it from its own page, or include such games)";
/// A game in a local archive collection (an archive mount whose archives are
/// on local storage and which answered), skipped because the person switched
/// off reading such collections. Not read: it neither failed nor is unmatched.
/// A game link that leads to another game already in the library.
pub const LINK_TO_LISTED_GAME: &str =
    "A symlink to another game already in your library: shown with that game, not checked twice";
pub const LOCAL_ARCHIVE_NOT_READ: &str = "In a local archive collection: skipped because \"Include games in local archive collections in background identification\" is off (switch it on to check them)";
/// EmuWiz may not read the file. It waits until that is allowed.
const NOT_READABLE: &str = "Unreadable file permissions";
const UNAVAILABLE: &str = "Unavailable file";
/// An installed game or a dump kept as a folder. Final while neither the
/// folder nor the catalogues change.
pub const GAME_IS_A_FOLDER: &str =
    "This game is a folder. Catalogues list single files, so there is nothing to compare it with";
/// What is inside an archive is above [`super::archive::limits::MAX_MEMBER_LOGICAL_BYTES`].
/// The reason goes on with the size and the limit ([`too_large_inside`]).
pub const GAME_TOO_LARGE: &str = "The game inside this archive is larger than EmuWiz can check";
pub const NO_DEFINITIVE_RESULT: &str =
    "No definitive content identity; catalogue hash coverage or available evidence is insufficient";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct VerificationMember {
    pub id: i64,
    pub path: PathBuf,
    pub platform: Option<String>,
}

fn membership(rows: &[PersistedArchive]) -> Vec<VerificationMember> {
    let mut members: Vec<_> = rows
        .iter()
        .map(|r| VerificationMember {
            id: r.id,
            path: r.absolute_path.clone(),
            platform: r.platform.clone(),
        })
        .collect();
    members.sort();
    members
}

/// What a preview needs to know about the whole library, worked out once.
/// Every catalogue of a set is previewed against the same library, and this
/// is the part of that work that is the size of the library, not of the set:
/// a pass over every row for its path count, a sorted copy of every row for
/// the membership guard, and a scan for the set's own rows: about 0.8 s for
/// a large library. A run of many small sets keeps one view for all of them.
pub struct LibraryView {
    rows: Vec<PersistedArchive>,
    path_counts: BTreeMap<PathBuf, usize>,
    members: std::sync::Arc<Vec<VerificationMember>>,
    by_id: HashMap<i64, usize>,
}

impl LibraryView {
    pub fn new(rows: Vec<PersistedArchive>) -> Self {
        let mut path_counts = BTreeMap::new();
        for row in &rows {
            *path_counts
                .entry(row.absolute_path.clone())
                .or_insert(0usize) += 1;
        }
        let mut by_id = HashMap::with_capacity(rows.len());
        for (position, row) in rows.iter().enumerate() {
            by_id.entry(row.id).or_insert(position);
        }
        Self {
            members: std::sync::Arc::new(membership(&rows)),
            rows,
            path_counts,
            by_id,
        }
    }
}

/// A preview-bound membership guard; its fields cannot be widened by callers.
#[derive(Debug)]
pub struct VerificationScope {
    members: std::sync::Arc<Vec<VerificationMember>>,
    /// For a check of chosen games: the id, place and system of exactly the
    /// games that can receive a result. The save compares these rows, looked
    /// up by id, and nothing else of the library: a game that is not saved
    /// cannot be harmed by the save, so it is not read.
    saved: Option<Vec<VerificationMember>>,
    eligible: BTreeMap<PathBuf, i64>,
    platform: String,
    source_id: String,
    pub(crate) catalogue_sha256: String,
}
impl VerificationScope {
    /// The games a save of a check of chosen games writes to (their ids), when
    /// only those need to be compared; `None` compares the whole library.
    pub(crate) fn saved_ids(&self) -> Option<Vec<i64>> {
        self.saved
            .as_ref()
            .map(|saved| saved.iter().map(|member| member.id).collect())
    }

    /// The places of those games.
    pub(crate) fn saved_places(&self) -> Vec<(i64, PathBuf)> {
        self.saved
            .iter()
            .flatten()
            .map(|member| (member.id, member.path.clone()))
            .collect()
    }

    pub(crate) fn validate(
        &self,
        rows: &[PersistedArchive],
        outcome: &DatAuditOutcome,
    ) -> Result<(), String> {
        let unchanged = match &self.saved {
            Some(saved) => membership(rows) == *saved,
            None => membership(rows) == *self.members,
        };
        if !unchanged {
            return Err(
                "Library membership changed. Preview again; no verification results were saved."
                    .into(),
            );
        }
        if outcome.catalogue_sha256.as_deref() != Some(self.catalogue_sha256.as_str())
            || outcome.source_id != self.source_id
            || outcome.platform.as_deref() != Some(self.platform.as_str())
            || outcome
                .report
                .entries
                .iter()
                .any(|e| !self.eligible.contains_key(Path::new(&e.local_path)))
            || outcome
                .archives
                .iter()
                .any(|a| !self.eligible.contains_key(&a.archive_path))
        {
            return Err("Audit outcome is outside the confirmed platform population.".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct VerificationExclusion {
    pub path: PathBuf,
    pub reason: String,
}

pub struct VerificationPreview {
    pub platform: String,
    pub catalogue_name: String,
    pub version: Option<String>,
    pub source: String,
    pub registration: String,
    pub sha256: String,
    pub catalogue_path: PathBuf,
    pub collection: Option<PathBuf>,
    pub selected_games: usize,
    pub eligible_games: usize,
    pub bytes: u64,
    pub formats: BTreeSet<String>,
    /// Formats for which every catalogue ROM has comparable loose-file hashes.
    pub negative_formats: BTreeSet<String>,
    pub exclusions: Vec<VerificationExclusion>,
    pub wrong_system: usize,
    pub unknown_system: usize,
    pub outside_collection: usize,
    /// Games on network or archive-mounted storage that would be eligible,
    /// but are not read by this check of many games (also in `exclusions`,
    /// as [`REMOTE_NOT_READ`]).
    pub remote_skipped: RemoteCount,
    /// Eligible games on such storage, read because the person asked.
    pub remote_included: RemoteCount,
    /// Of `remote_skipped`: games in local archive collections (archive
    /// mounts proven to be backed by local archives, answering), skipped
    /// only because the person switched reading them off (also in
    /// `exclusions`, as [`LOCAL_ARCHIVE_NOT_READ`]).
    pub local_archive_skipped: RemoteCount,
    /// Eligible games in local archive collections, read as local work
    /// (not counted in `remote_included`).
    pub local_archive_included: RemoteCount,
    scope: VerificationScope,
    database_path: PathBuf,
    request: DatAuditRequest,
    /// The disks of a TOSEC list EmuWiz downloaded itself.
    downloaded_disks: Option<super::dim_contents::DownloadedDisks>,
    fingerprints: BTreeMap<PathBuf, std::fs::Metadata>,
    /// Library rows that are links read through to a game file, or lie below a
    /// linked folder (results are saved under the library's own path).
    links_followed: BTreeSet<PathBuf>,
    /// The network mounts those links may lead into: only where the person
    /// asked for the game, and the mount answered.
    link_mounts_allowed: BTreeSet<PathBuf>,
    // Frozen physical audit population, including descriptor companions that
    // are not Library rows. Only scope.eligible may receive saved identities.
    targets: CatalogueAuditTargets,
    // Private catalogue bytes live through the run and are never a user write target.
    _snapshot: std::sync::Arc<tempfile::TempDir>,
    /// One selected game: its save touches only that game's evidence, so the
    /// library-wide disc-order rebuild is not run.
    single_game: bool,
    /// A bounded set of rows chosen by a re-check (see `execute`).
    rows_population: bool,
}

/// Which library rows a verification may hash and save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerificationPopulation {
    /// Every row assigned to the platform, optionally under one folder.
    /// Games on network or archive-mounted storage are read only when the
    /// person confirmed that (`include_remote`).
    Platform {
        collection: Option<PathBuf>,
        include_remote: bool,
        /// Games in local archive collections (see
        /// [`crate::dat::archive_mounts::ArchiveMounts::readable`]) are read
        /// unless the person switched that off. Genuinely remote or
        /// unanswering storage still needs `include_remote`.
        include_local_archives: bool,
    },
    /// Exactly one library row, bound to the path the person was shown. Any
    /// other row is never examined, and the preview fails rather than widen.
    Game { archive_id: i64, path: PathBuf },
    /// A bounded set of library rows, each bound to the path it had when the
    /// set was chosen. Rows outside the set are never examined. A row that
    /// has moved, left the library or changed system is excluded with its
    /// reason; the rest are still checked. Used by the saved-evidence
    /// re-audit, which commits one such set at a time. Of the rows on
    /// network or archive-mounted storage only those in `remote` are read.
    Rows {
        rows: BTreeMap<i64, PathBuf>,
        remote: BTreeSet<i64>,
    },
}

fn size_of(files: &[PathBuf]) -> u64 {
    files
        .iter()
        .filter_map(|file| std::fs::symlink_metadata(file).ok())
        .map(|m| m.len())
        .sum()
}
fn ext(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}
/// Whether a game file can be compared with this entry: an ordinary file with
/// an MD5 or SHA-1. A catalogue with no such entry verifies nothing.
pub(crate) fn has_comparable_checksum(game: &super::model::DatGameEntry) -> bool {
    game.all_roms().any(|r| {
        r.loadflag.is_none()
            && (r.md5.is_some() || r.sha1.is_some())
            && !ext(Path::new(&r.name)).is_empty()
    })
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn digest(path: &Path) -> Result<String, String> {
    let mut file = crate::safe_read::open_bounded_read(path, &TrustedRoots::none())
        .map_err(|e| e.detail())?
        .into_file();
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex(&hasher.finalize()))
}
/// Whether `path` is still the file object `before` described. A game link
/// is compared as the file it leads to, so a link pointed elsewhere is a
/// change.
fn still_same(path: &Path, before: &std::fs::Metadata) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(now) if now.file_type().is_symlink() => {
            std::fs::metadata(path).is_ok_and(|after| same_file(before, &after))
        }
        now => now.is_ok_and(|after| same_file(before, &after)),
    }
}

pub(crate) fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.is_file()
        && b.is_file()
        && a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.len() == b.len()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

/// Archives smaller than the first are not asked for their contents: reading
/// one costs little. No file inside one is unpacked above the second.
fn sizes_inside_archives() -> (u64, u64) {
    #[cfg(test)]
    if let Some(sizes) = tests::SIZES_INSIDE.with(std::cell::Cell::get) {
        return sizes;
    }
    (1 << 29, super::archive::limits::MAX_MEMBER_LOGICAL_BYTES)
}

fn the_limit_is(limit: u64) -> String {
    format!("; the limit is {})", gigabytes(limit))
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// Why no game in the archive at `path` can be checked, when its own list of
/// contents says that each is too large to be unpacked. Nothing else of the
/// archive is read. Files that are no games (a text, a picture) do not count,
/// and one game small enough has the archive read as before.
fn too_large_inside(path: &Path) -> Option<String> {
    let limit = sizes_inside_archives().1;
    let smallest = smallest_game_inside(path)?;
    (smallest > limit).then(|| {
        let (size, limit) = (gigabytes(smallest), the_limit_is(limit));
        format!("{GAME_TOO_LARGE} ({size}{limit}")
    })
}

/// The size of the smallest game in the archive, by its list of contents.
fn smallest_game_inside(path: &Path) -> Option<u64> {
    use crate::identity_source::hashing::HashAllowance;
    #[cfg(test)]
    tests::ASKED_FOR_CONTENTS.with(|asked| asked.set(asked.get() + 1));
    let cancel = AtomicBool::new(false);
    let contents: Vec<(String, Option<u64>)> = if ext(path) == "7z" {
        // Opened by the usual limits, one with a file above them is refused
        // without its contents.
        super::archive::sevenz::SevenZArchiveSource::open(
            path,
            &crate::scan_links::library_link_roots(path),
            super::archive::limits::ArchiveLimits::allowing(HashAllowance::asked()),
            &cancel,
        )
        .ok()?
        .member_metadata()
        .map(|(name, size)| (name.to_string(), Some(size)))
        .collect()
    } else {
        let listing = crate::archive_member::list_members(path, &cancel).ok()?;
        if listing.truncated {
            return None;
        }
        let members = listing.members.into_iter();
        members.map(|member| (member.name, member.size)).collect()
    };
    let games = contents.into_iter().filter(|(name, _)| {
        let extension = ext(Path::new(name));
        !name.ends_with('/')
            && !crate::ingestion::discovery::is_known_non_game_extension(&extension)
    });
    let sizes: Option<Vec<u64>> = games.map(|(_, size)| size).collect();
    sizes?.into_iter().min()
}

/// Whether `reason` is [`too_large_inside`]'s for the limit of this version:
/// a version with a higher one asks the game again.
pub(super) fn is_too_large_now(reason: &str) -> bool {
    reason.starts_with(GAME_TOO_LARGE) && reason.ends_with(&the_limit_is(sizes_inside_archives().1))
}

/// Whether `platform` is a system whose games are arcade machines
/// ([`super::identity::ARCADE_MACHINE_SYSTEMS`]).
/// Why an arcade-machine game's archive got no result from a MAME list, in
/// the game's own terms: which set it holds part of, or that no list covers
/// it. `None` for any other system (their wording is unchanged), and when
/// the archive's files are not all read. Never a title: only a complete set
/// is verified, by what it holds and never by its name.
fn arcade_machine_set_reason(
    outcome: &DatAuditOutcome,
    archive: &super::sources::audit_run::DatArchiveAudit,
) -> Option<String> {
    if !is_arcade_machine_system(outcome.platform.as_deref()?) {
        return None;
    }
    let mut sets: Vec<&super::set::SetResolution> = outcome
        .sets
        .iter()
        .filter(|set| set.archive_path == archive.archive_path)
        .collect();
    if sets.is_empty() {
        return Some(NO_LIST_COVERS_SET.into());
    }
    sets.sort_by_key(|set| std::cmp::Reverse(set.members_verified.len()));
    if let Some(set) = sets.iter().find(|set| {
        !set.members_borrowed.is_empty() && set.members_verified.len() == set.members_required.len()
    }) {
        return Some(format!(
            "It holds its own files of the set \"{}\", but that set also needs {} file(s) from its parent set; no title is applied. Keep the parent set in the library.",
            set.identity.game_name,
            set.members_borrowed.len()
        ));
    }
    let named = |set: &super::set::SetResolution| {
        format!(
            "\"{}\" ({} of {} files)",
            set.identity.game_name,
            set.members_verified.len(),
            set.members_required.len()
        )
    };
    let listed: Vec<String> = sets.iter().take(3).map(|set| named(set)).collect();
    let more = sets.len().saturating_sub(listed.len());
    let tail = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    Some(if sets.len() == 1 {
        format!(
            "It holds only part of the set {}; no title is applied. Add the missing files to complete it.",
            listed[0]
        )
    } else {
        format!(
            "More than one set could be this one: {}{tail}; no title is applied, and none is picked.",
            listed.join(", ")
        )
    })
}

pub(crate) fn is_arcade_machine_system(platform: &str) -> bool {
    super::identity::ARCADE_MACHINE_SYSTEMS
        .iter()
        .any(|system| super::catalogue_recognition::same_platform(system, platform))
}

/// Whether the frozen catalogue is for `platform`, from its own header.
///
/// An ordinary game list must name `platform`. Any other header is only
/// accepted when the person set that system for the catalogue themselves
/// (`chosen`; a system applied from a recognised header is not a choice),
/// and only where it leaves the system open: extras, homebrew and Non-Redump
/// discs of that system, one of several systems it names, a system EmuWiz
/// does not know, or no name (see [`CatalogueRecognition::allows_choice`]).
/// A header with no name is read from its description by the same rules.
///
/// [`CatalogueRecognition::allows_choice`]: super::catalogue_recognition::CatalogueRecognition::allows_choice
fn catalogue_is_for(parsed: &ParsedDat, platform: &str, chosen: Option<&str>) -> bool {
    use super::catalogue_recognition::{CatalogueRecognition, recognise_catalogue, same_platform};
    let ecosystem = Some(parsed.source.ecosystem);
    // A MAME arcade list is the list for every arcade-machine system.
    if parsed.source.ecosystem == DatEcosystem::MAMEArcade && is_arcade_machine_system(platform) {
        return true;
    }
    let chosen_here = || {
        chosen
            .and_then(crate::canonical_platform_for_alias)
            .is_some_and(|assigned| same_platform(assigned, platform))
    };
    let mut recognition = recognise_catalogue(parsed.source.name.as_deref(), ecosystem);
    if recognition == CatalogueRecognition::NoName {
        // The description never gets looser rules than a name would: a
        // "Non-Redump - ..." or extras description still needs the choice.
        recognition = recognise_catalogue(parsed.source.description.as_deref(), ecosystem);
    }
    match &recognition {
        CatalogueRecognition::Games { .. } => recognition.is_for(platform),
        // A list of extras (Educational, Multimedia, Homebrew...) whose header
        // names exactly this system may give a positive match by full hash
        // equality for it, like any other list of that system. It never
        // stands alone (see [`is_extras_list`]).
        CatalogueRecognition::Extras { .. } => recognition.is_for(platform),
        // Anything else counts only for a system the person chose themselves.
        // File names, folders and game names alone never back a system.
        _ => chosen_here() && recognition.allows_choice(platform),
    }
}

/// Whether the catalogue is a list of extras for one system by its header
/// and no person set its system: it is used with the system's game lists,
/// never alone, and a game missing from it is never called absent for that
/// reason (`reaudit::catalogues_for` leaves a system whose only lists are such
/// extras unchecked).
pub(crate) fn is_extras_list(parsed: &ParsedDat, assigned: Option<&str>) -> bool {
    use super::catalogue_recognition::{CatalogueRecognition, recognise_catalogue};
    if assigned.is_some() {
        return false;
    }
    let ecosystem = Some(parsed.source.ecosystem);
    let mut recognition = recognise_catalogue(parsed.source.name.as_deref(), ecosystem);
    if recognition == CatalogueRecognition::NoName {
        recognition = recognise_catalogue(parsed.source.description.as_deref(), ecosystem);
    }
    matches!(recognition, CatalogueRecognition::Extras { .. })
}

/// Whether the catalogue counts for `platform` only as a list of PlayStation
/// packages: it is no list of that system, but a package kept there may be in
/// it. Its match names the package; the system stays the one it is kept under.
pub(crate) fn is_for_packages_only(
    parsed: &ParsedDat,
    assigned: Option<&str>,
    chosen: Option<&str>,
    platform: &str,
) -> bool {
    use super::catalogue_recognition::{is_playstation, playstation_package_list};
    is_playstation(platform)
        && parsed
            .source
            .name
            .as_deref()
            .is_some_and(|name| playstation_package_list(name).is_some())
        && (!catalogue_is_for(parsed, platform, chosen) || assigned_elsewhere(assigned, platform))
}

/// Whether the catalogue is set to another system than `platform`.
fn assigned_elsewhere(assigned: Option<&str>, platform: &str) -> bool {
    assigned
        .and_then(crate::canonical_platform_for_alias)
        // The same rule as recognition: equivalent ids (PC Engine and
        // TurboGrafx-16) name one system.
        .is_some_and(|p| !super::catalogue_recognition::same_platform(p, platform))
}

/// Why a file that is no package is not compared with a list that counts for
/// its system only as a list of packages.
pub(crate) const ONLY_FOR_PACKAGES: &str = "This list holds PlayStation packages of another system";

/// Whether a verification of `platform` against this catalogue would be
/// refused before any game is looked at, by the rules the preview applies
/// to the frozen bytes (`parsed`). Reads nothing.
fn catalogue_fits(
    resolved: &ResolvedCatalogue,
    parsed: &ParsedDat,
    platform: &str,
) -> Result<(), String> {
    if resolved.kind != DatSourceKind::File {
        return Err("Choose one installed DAT file, not an aggregate folder.".into());
    }
    let packages_only = is_for_packages_only(
        parsed,
        resolved.assigned_platform.as_deref(),
        resolved.chosen_platform(),
        platform,
    );
    if !packages_only && !catalogue_is_for(parsed, platform, resolved.chosen_platform()) {
        // Says where it is fixed too: the preview has no control for it
        // (#753 acceptance, Amiberry B1).
        return Err(
            "Catalogue platform is unknown, ambiguous or incompatible with the selected system. To fix it, open All Tools > DAT Catalogues, select this catalogue and use \"Change…\" beside Platform to set the system it is for."
                .into(),
        );
    }
    if !packages_only
        && assigned_elsewhere(resolved.assigned_platform.as_deref(), platform)
        // A MAME arcade list assigned to one arcade-machine system serves
        // every arcade-machine system.
        && !(parsed.source.ecosystem == DatEcosystem::MAMEArcade
            && is_arcade_machine_system(platform))
    {
        return Err("Assigned and parsed catalogue platforms disagree.".into());
    }
    if parsed.source.ecosystem == DatEcosystem::MAMEArcade && !is_arcade_machine_system(platform) {
        return Err(
            "Use the existing MAME collection health workflow for arcade set verification.".into(),
        );
    }
    if !parsed.games.iter().any(has_comparable_checksum) {
        return Err("This catalogue has no supported ROM content hashes. Names, CRC-only, SHA-256-only and disk-only catalogues cannot provide this verification.".into());
    }
    Ok(())
}

/// [`catalogue_fits`] for a catalogue as it is resolved now (its parsed
/// bytes). The preview checks the same again on the bytes it freezes.
pub fn catalogue_fits_platform(resolved: &ResolvedCatalogue, platform: &str) -> Result<(), String> {
    catalogue_fits(resolved, &resolved.parsed, platform)
}

/// Metadata-only ROM population preview; DAT bytes are frozen and parsed on the worker.
pub fn preview_library_verification(
    resolved: ResolvedCatalogue,
    database_path: PathBuf,
    platform: String,
    collection: Option<PathBuf>,
) -> Result<VerificationPreview, String> {
    preview_verification(
        &resolved,
        database_path,
        platform,
        VerificationPopulation::Platform {
            collection,
            include_remote: false,
            include_local_archives: true,
        },
        None,
        None,
    )
}

/// [`preview_library_verification`] with the games on network and
/// archive-mounted storage included. Executing it reads them, so it is only
/// for a person who was shown [`VerificationPreview::remote_included`] and
/// confirmed it.
pub fn preview_library_verification_with_remote(
    resolved: ResolvedCatalogue,
    database_path: PathBuf,
    platform: String,
    collection: Option<PathBuf>,
) -> Result<VerificationPreview, String> {
    preview_verification(
        &resolved,
        database_path,
        platform,
        VerificationPopulation::Platform {
            collection,
            include_remote: true,
            include_local_archives: true,
        },
        None,
        None,
    )
}

/// [`preview_library_verification`] with both storage choices given: games on
/// genuinely remote storage (`include_remote`, confirmed by the person after
/// seeing count and size) and games in local archive collections
/// (`include_local_archives`, the person's standing setting, on unless they
/// switched it off).
pub fn preview_library_verification_scoped(
    resolved: ResolvedCatalogue,
    database_path: PathBuf,
    platform: String,
    collection: Option<PathBuf>,
    include_remote: bool,
    include_local_archives: bool,
) -> Result<VerificationPreview, String> {
    preview_verification(
        &resolved,
        database_path,
        platform,
        VerificationPopulation::Platform {
            collection,
            include_remote,
            include_local_archives,
        },
        None,
        None,
    )
}

#[cfg(test)]
thread_local! {
    /// Test-only: the archive mounts a preview sees (no test can rely on a
    /// real FUSE mount).
    pub(crate) static ARCHIVE_MOUNTS_OVERRIDE: std::cell::RefCell<
        Option<super::archive_mounts::ArchiveMounts>,
    > = const { std::cell::RefCell::new(None) };
}

/// The archive mounts of this system, each looked at once (a stalled one is
/// never read). Loaded only when a preview meets a game on weak storage.
pub(crate) fn local_archive_mounts() -> super::archive_mounts::ArchiveMounts {
    #[cfg(test)]
    if let Some(mounts) = ARCHIVE_MOUNTS_OVERRIDE.with(|hook| hook.borrow().clone()) {
        return mounts;
    }
    let mut mounts = super::archive_mounts::ArchiveMounts::load();
    mounts.probe(std::time::Duration::from_secs(3));
    mounts
}

/// The same preview for a bounded set of library rows (see
/// [`VerificationPopulation::Rows`]). The library-wide disc-order rebuild is
/// left to the caller, once, after its last set.
pub fn preview_rows_verification(
    resolved: ResolvedCatalogue,
    database_path: PathBuf,
    platform: String,
    rows: BTreeMap<i64, PathBuf>,
    remote: BTreeSet<i64>,
) -> Result<VerificationPreview, String> {
    preview_verification(
        &resolved,
        database_path,
        platform,
        VerificationPopulation::Rows { rows, remote },
        None,
        None,
    )
}

/// [`preview_rows_verification`] over library rows the caller loaded once
/// (`library`, from [`Database::load_archives`]) for several catalogues.
/// The library's membership is compared again before anything is saved.
pub fn preview_rows_verification_in(
    resolved: ResolvedCatalogue,
    database_path: PathBuf,
    platform: String,
    rows: BTreeMap<i64, PathBuf>,
    remote: BTreeSet<i64>,
    library: &LibraryView,
) -> Result<VerificationPreview, String> {
    preview_verification(
        &resolved,
        database_path,
        platform,
        VerificationPopulation::Rows { rows, remote },
        Some(library),
        None,
    )
}

/// [`preview_rows_verification_in`] for a catalogue already frozen for the run
/// (see [`FrozenCatalogue`]): nothing of the catalogue is read again.
pub fn preview_rows_verification_frozen(
    resolved: &ResolvedCatalogue,
    frozen: &FrozenCatalogue,
    database_path: PathBuf,
    platform: String,
    rows: BTreeMap<i64, PathBuf>,
    remote: BTreeSet<i64>,
    library: &LibraryView,
) -> Result<VerificationPreview, String> {
    preview_verification(
        resolved,
        database_path,
        platform,
        VerificationPopulation::Rows { rows, remote },
        Some(library),
        Some(frozen),
    )
}

/// The same preview for exactly one library game. Fails, and checks nothing,
/// when that game is gone, moved, on another system, shared by several rows
/// or not eligible; it never falls back to the platform population.
pub fn preview_game_verification(
    resolved: ResolvedCatalogue,
    database_path: PathBuf,
    platform: String,
    archive_id: i64,
    path: PathBuf,
) -> Result<VerificationPreview, String> {
    preview_verification(
        &resolved,
        database_path,
        platform,
        VerificationPopulation::Game { archive_id, path },
        None,
        None,
    )
}

/// A catalogue read, hashed, copied and parsed once, for the sets of one run:
/// every set of a run is checked against the very bytes frozen here, and
/// saves the digest of them. The copy lives as long as the longest preview
/// that uses it.
pub struct FrozenCatalogue {
    snapshot: std::sync::Arc<tempfile::TempDir>,
    frozen: PathBuf,
    parsed: ParsedDat,
    sha256: String,
}

impl FrozenCatalogue {
    pub(crate) fn parsed(&self) -> &ParsedDat {
        &self.parsed
    }

    pub(crate) fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Reads `resolved`'s file once, refusing one that changed meanwhile.
    pub fn freeze(resolved: &ResolvedCatalogue) -> Result<Self, String> {
        let limits = DatLimits::default();
        let snapshot = tempfile::tempdir().map_err(|e| e.to_string())?;
        let frozen = snapshot.path().join("catalogue.dat");
        let mut bytes = Vec::new();
        crate::safe_read::open_bounded_read(&resolved.backing_path, &TrustedRoots::none())
            .map_err(|e| e.detail())?
            .into_file()
            .take(limits.max_file_size + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > limits.max_file_size {
            return Err("Catalogue exceeds the parser limit.".into());
        }
        let sha256 = hex(&Sha256::digest(&bytes));
        std::fs::write(&frozen, bytes).map_err(|e| e.to_string())?;
        let parsed = parse_dat_file(&frozen, limits)
            .map_err(|e| e.to_string())?
            .dat;
        if parsed.source.ecosystem != resolved.ecosystem
            || parsed.source.name != resolved.parsed.source.name
            || digest(&resolved.backing_path)? != sha256
        {
            return Err("Catalogue changed while preparing the preview. Preview again.".into());
        }
        if let super::catalogue_selection::CatalogueRef::ManagedCurrent {
            snapshot_sha256, ..
        } = &resolved.reference
            && snapshot_sha256 != &sha256
        {
            return Err("Managed catalogue snapshot changed.".into());
        }
        Ok(Self {
            snapshot: std::sync::Arc::new(snapshot),
            frozen,
            parsed,
            sha256,
        })
    }
}

fn preview_verification(
    resolved: &ResolvedCatalogue,
    database_path: PathBuf,
    platform: String,
    population: VerificationPopulation,
    library: Option<&LibraryView>,
    frozen: Option<&FrozenCatalogue>,
) -> Result<VerificationPreview, String> {
    let collection = match &population {
        VerificationPopulation::Platform { collection, .. } => collection.clone(),
        VerificationPopulation::Game { .. } | VerificationPopulation::Rows { .. } => None,
    };
    let single = match &population {
        VerificationPopulation::Game { archive_id, path } => Some((*archive_id, path.clone())),
        VerificationPopulation::Platform { .. } | VerificationPopulation::Rows { .. } => None,
    };
    let mut chosen_rows = match &population {
        VerificationPopulation::Rows { rows, .. } => Some(rows.clone()),
        _ => None,
    };
    // Whether a row on network or archive-mounted storage may be read: the
    // one game the person chose, or games they confirmed by count and size.
    let reads_remote = |id: i64| match &population {
        VerificationPopulation::Platform { include_remote, .. } => *include_remote,
        VerificationPopulation::Game { .. } => true,
        VerificationPopulation::Rows { remote, .. } => remote.contains(&id),
    };
    // Whether a row in a local archive collection may be read: by system on
    // the person's standing setting (or their confirmation for all remote
    // storage); a chosen game or chosen rows as for remote storage.
    let reads_local_archive = |id: i64| match &population {
        VerificationPopulation::Platform {
            include_remote,
            include_local_archives,
            ..
        } => *include_local_archives || *include_remote,
        VerificationPopulation::Game { .. } => true,
        VerificationPopulation::Rows { remote, .. } => remote.contains(&id),
    };
    // Looked at once, and only when a game on weak storage is met.
    let mut archive_mounts: Option<super::archive_mounts::ArchiveMounts> = None;
    let mut in_local_archive = |path: &Path| {
        archive_mounts
            .get_or_insert_with(local_archive_mounts)
            .readable(path)
    };
    // Game links, followed with the scanner's resolver; made when the first
    // link is met.
    let mut links: Option<crate::storage_class::Links> = None;
    let mut link_mounts: Option<super::archive_mounts::ArchiveMounts> = None;
    if resolved.kind != DatSourceKind::File {
        return Err("Choose one installed DAT file, not an aggregate folder.".into());
    }
    let canonical =
        crate::canonical_platform_for_alias(&platform).ok_or("Choose a known system.")?;
    if canonical != platform {
        return Err("Choose a canonical system.".into());
    }
    let limits = DatLimits::default();
    let owned;
    let cat = match frozen {
        Some(frozen) => frozen,
        None => {
            owned = FrozenCatalogue::freeze(resolved)?;
            &owned
        }
    };
    let parsed = &cat.parsed;
    let sha256 = cat.sha256.clone();
    let frozen = cat.frozen.clone();
    let snapshot = cat.snapshot.clone();
    catalogue_fits(resolved, parsed, &platform)?;
    let packages_only = is_for_packages_only(
        parsed,
        resolved.assigned_platform.as_deref(),
        resolved.chosen_platform(),
        &platform,
    );
    let formats: BTreeSet<_> = parsed
        .games
        .iter()
        .flat_map(|g| g.all_roms())
        .filter(|r| r.loadflag.is_none() && (r.md5.is_some() || r.sha1.is_some()))
        .map(|r| ext(Path::new(&r.name)))
        .filter(|e| !e.is_empty())
        .collect();
    let weak_formats: BTreeSet<_> = parsed
        .games
        .iter()
        .flat_map(|g| g.all_roms())
        .filter(|r| r.loadflag.is_some() || (r.md5.is_none() && r.sha1.is_none()))
        .map(|r| ext(Path::new(&r.name)))
        .collect();
    let negative_formats = if weak_formats.contains("") {
        BTreeSet::new()
    } else {
        formats.difference(&weak_formats).cloned().collect()
    };
    let header_kind = super::header_match::header_kind_for_platform(&platform);
    let built;
    let view: &LibraryView = match library {
        Some(library) => library,
        None => {
            let db = Database::open_read_only(&database_path).map_err(|e| e.to_string())?;
            built = LibraryView::new(
                db.load_archives_without_reports()
                    .map_err(|e| e.to_string())?,
            );
            &built
        }
    };
    let rows = view.rows.as_slice();
    let path_counts = &view.path_counts;
    let mut preview = VerificationPreview {
        platform: platform.clone(),
        catalogue_name: parsed
            .source
            .name
            .clone()
            .unwrap_or(resolved.display_name.clone()),
        version: parsed.source.version.clone(),
        source: format!(
            "{} · {} · {}",
            parsed.source.ecosystem.label(),
            parsed
                .source
                .author
                .as_deref()
                .unwrap_or("author not stated"),
            parsed
                .source
                .homepage
                .as_deref()
                .unwrap_or("source not stated")
        ),
        registration: match &resolved.provenance {
            super::catalogue_selection::CatalogueProvenance::UserRegistered => {
                "User-registered local DAT; verify its publisher before confirming".into()
            }
            super::catalogue_selection::CatalogueProvenance::NoIntroPackProjection => {
                "Imported No-Intro pack".into()
            }
            super::catalogue_selection::CatalogueProvenance::TosecReleasePackProjection {
                pack_id,
            } => format!("Imported TOSEC release pack {pack_id}"),
            super::catalogue_selection::CatalogueProvenance::EmuWizManaged { provider } => {
                format!("Managed installed catalogue ({})", provider.label())
            }
        },
        sha256: sha256.clone(),
        catalogue_path: resolved.backing_path.clone(),
        collection: collection.clone(),
        selected_games: 0,
        eligible_games: 0,
        bytes: 0,
        formats,
        negative_formats,
        exclusions: vec![],
        wrong_system: 0,
        unknown_system: 0,
        outside_collection: 0,
        remote_skipped: RemoteCount::default(),
        remote_included: RemoteCount::default(),
        local_archive_skipped: RemoteCount::default(),
        local_archive_included: RemoteCount::default(),
        scope: VerificationScope {
            members: view.members.clone(),
            saved: None,
            eligible: BTreeMap::new(),
            platform: platform.clone(),
            source_id: resolved.source_id.clone(),
            catalogue_sha256: sha256.clone(),
        },
        database_path,
        request: resolved.to_dat_audit_request(PathBuf::from("/"), limits, None),
        downloaded_disks: (resolved.tosec_download.as_ref() == Some(&sha256))
            .then(|| super::dim_contents::DownloadedDisks::read(&frozen))
            .flatten(),
        fingerprints: BTreeMap::new(),
        links_followed: BTreeSet::new(),
        link_mounts_allowed: BTreeSet::new(),
        targets: CatalogueAuditTargets::default(),
        _snapshot: snapshot,
        single_game: single.is_some() || chosen_rows.is_some(),
        rows_population: chosen_rows.is_some(),
    };
    let mut remote_files = BTreeSet::new();
    preview.request.dat_path = frozen;
    preview.request.platform = Some(platform);
    // A population of chosen rows looks at those rows only, in library order
    // (the order the exclusions are reported in); any other population looks
    // at every row.
    let positions: Vec<usize> = match &chosen_rows {
        Some(chosen) => {
            let mut found: Vec<usize> = chosen
                .keys()
                .filter_map(|id| view.by_id.get(id).copied())
                .collect();
            found.sort_unstable();
            found
        }
        None => (0..rows.len()).collect(),
    };
    for position in positions {
        let row = &rows[position];
        if let Some((id, path)) = &single {
            if row.id != *id {
                continue;
            }
            if &row.absolute_path != path {
                return Err(
                    "This game's library location changed. Open it again. Nothing was checked."
                        .into(),
                );
            }
        }
        let chosen_path = match chosen_rows.as_mut() {
            Some(chosen) => match chosen.remove(&row.id) {
                Some(path) => Some(path),
                None => continue,
            },
            None => None,
        };
        if let Some(expected) = &chosen_path
            && expected != &row.absolute_path
        {
            preview.selected_games += 1;
            preview.exclusions.push(VerificationExclusion {
                path: expected.clone(),
                reason: "Library location changed since this check was planned".into(),
            });
            continue;
        }
        let assigned = row
            .platform
            .as_deref()
            .and_then(crate::canonical_platform_for_alias);
        if assigned != Some(preview.platform.as_str()) {
            if chosen_path.is_some() {
                preview.selected_games += 1;
                preview.exclusions.push(VerificationExclusion {
                    path: row.absolute_path.clone(),
                    reason: format!("No longer assigned to {}", preview.platform),
                });
                continue;
            }
            if single.is_some() {
                return Err(format!(
                    "This game is not assigned to {}. Nothing was checked.",
                    preview.platform
                ));
            }
            if assigned.is_none() {
                preview.unknown_system += 1;
            } else {
                preview.wrong_system += 1;
            }
            continue;
        }
        if collection
            .as_ref()
            .is_some_and(|root| !row.absolute_path.starts_with(root))
        {
            preview.outside_collection += 1;
            continue;
        }
        preview.selected_games += 1;
        let path = row.absolute_path.clone();
        if packages_only && !super::catalogue_recognition::is_package(&path) {
            preview.exclusions.push(VerificationExclusion {
                path,
                reason: ONLY_FOR_PACKAGES.into(),
            });
            continue;
        }
        // A link to a game file on this computer is read through it, and so is
        // a game below a linked folder (a whole system kept on another drive);
        // the library row stays what results are saved under. Where such a
        // folder leads is settled before anything behind it is looked at.
        let linked_folder = crate::scan_links::linked_folder_above(&path);
        let mut metadata = match &linked_folder {
            Some(_) => Err(std::io::ErrorKind::NotFound.into()),
            None => std::fs::symlink_metadata(&path),
        };
        let mut link_into_archive = false;
        let mut link_into_remote = false;
        if linked_folder.is_some()
            || metadata
                .as_ref()
                .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            use crate::storage_class::{Links, Resolved, StorageClass};
            let mounts = link_mounts.get_or_insert_with(local_archive_mounts);
            let followed = links
                .get_or_insert_with(|| Links::new(mounts))
                .resolve(&path, mounts);
            match followed {
                // The same file as another game in the library: that game is
                // checked, the link is one more place it is found (shown
                // with it), never a second identity.
                Resolved::File { target, .. } if path_counts.contains_key(&target) => {
                    preview.exclusions.push(VerificationExclusion {
                        path,
                        reason: format!("{LINK_TO_LISTED_GAME} ({})", target.display()),
                    });
                    continue;
                }
                Resolved::File {
                    class: class @ (StorageClass::LocalDisk | StorageClass::LocalArchiveMount),
                    ..
                } => {
                    if class == StorageClass::LocalArchiveMount && !reads_local_archive(row.id) {
                        let len = std::fs::metadata(&path).map_or(0, |m| m.len());
                        preview.remote_skipped.add(read_volume(&path, len));
                        preview.local_archive_skipped.add(read_volume(&path, len));
                        preview.exclusions.push(VerificationExclusion {
                            path,
                            reason: LOCAL_ARCHIVE_NOT_READ.into(),
                        });
                        continue;
                    }
                    link_into_archive = class == StorageClass::LocalArchiveMount;
                    metadata = std::fs::metadata(&path);
                }
                // On network storage: like a game file kept there itself, read
                // only when the person asked, and only where it answers.
                Resolved::File { target, .. } => {
                    if !reads_remote(row.id) {
                        preview.remote_skipped.add(0);
                        preview.exclusions.push(VerificationExclusion {
                            path,
                            reason: REMOTE_NOT_READ.into(),
                        });
                        continue;
                    }
                    if let Err(why) =
                        preview.allow_remote_link(linked_folder.as_ref().unwrap_or(&path))
                    {
                        preview.exclusions.push(VerificationExclusion {
                            path,
                            reason: format!(
                                "A link to a game that cannot be read now ({}): {why}",
                                target.display()
                            ),
                        });
                        continue;
                    }
                    link_into_remote = true;
                    metadata = std::fs::metadata(&path);
                }
                Resolved::Unsupported(why) => {
                    preview
                        .exclusions
                        .push(VerificationExclusion { path, reason: why });
                    continue;
                }
                Resolved::Itself => metadata = std::fs::symlink_metadata(&path),
            }
            if metadata.as_ref().is_ok_and(|metadata| metadata.is_file()) {
                preview.links_followed.insert(path.clone());
            }
        }
        let reason = if path_counts[&path] != 1 {
            Some("Ambiguous library path shared by multiple rows")
        } else if metadata.as_ref().is_err() {
            Some(UNAVAILABLE)
        } else if metadata.as_ref().unwrap().is_dir() {
            Some(GAME_IS_A_FOLDER)
        } else if !metadata.as_ref().unwrap().is_file() {
            Some("Unsupported directory, symlink or special file")
        } else if path.to_str().is_none() {
            Some("Unsupported non-Unicode path in the current audit engine")
        } else if {
            use std::os::unix::fs::PermissionsExt;
            metadata.as_ref().unwrap().permissions().mode() & 0o444 == 0
        } {
            Some(NOT_READABLE)
        } else if crate::ingestion::discovery::is_known_non_game_extension(&ext(&path)) {
            Some("Unrelated support file")
        } else if !preview.formats.contains(&ext(&path))
            && !(parsed.source.packing_policy != DatPackingPolicy::FileOnly
                && matches!(ext(&path).as_str(), "zip" | "7z"))
            // A headered NES/Lynx/7800 file (".nes", ".lnx", ".a78") is
            // compared with a headerless catalogue (".unh", ".lyx", ".bin")
            // after its verified header is ignored. Its extension is never in
            // that catalogue's formats, so it can only be verified, never
            // recorded as a definitive negative.
            && !header_kind.is_some_and(|kind| extension_fits_kind(&path, kind))
            // A raw X68000 disk is compared as the DIM image a catalogue lists.
            && !(super::dim_contents::is_x68000(Some(&preview.platform))
                && super::dim_contents::raw_disk_name(&path))
            // A CHD holds a Redump disc's tracks; the audit hashes each one as
            // Redump hashed its `.bin` (see `dat::chd_track_audit`).
            && !(ext(&path) == "chd"
                && (parsed.source.ecosystem == DatEcosystem::Redump
                    || super::chd_track_audit::lists_disc_files(&parsed.games)))
            // A GameCube `.rvz` holds the `.iso` a Redump list names.
            && !(super::rvz_disc::is_gamecube_rvz(&path, Some(&preview.platform))
                && super::rvz_disc::lists_discs(&parsed.games))
        {
            Some(NOT_IN_CATALOGUE_FORMATS)
        } else {
            None
        };
        if let Some(reason) = reason {
            preview.exclusions.push(VerificationExclusion {
                path,
                reason: reason.into(),
            });
            continue;
        }
        let metadata = metadata.unwrap();
        // Only an archive that will be read is asked what is in it: one whose
        // storage has the game left alone gets that answer further down. A list
        // that names archives of this kind compares the archive itself.
        let ask_for_contents = metadata.len() >= sizes_inside_archives().0
            && matches!(ext(&path).as_str(), "zip" | "7z" | "rar")
            && !preview.formats.contains(&ext(&path))
            && (preview.links_followed.contains(&path)
                || !crate::identity_source::hashing::is_remote(&path)
                || if in_local_archive(&path) {
                    reads_local_archive(row.id)
                } else {
                    reads_remote(row.id)
                });
        if ask_for_contents && let Some(reason) = too_large_inside(&path) {
            preview
                .exclusions
                .push(VerificationExclusion { path, reason });
            continue;
        }
        // Last, so only games this check could otherwise read are counted.
        if link_into_archive {
            preview
                .local_archive_included
                .add(read_volume(&path, metadata.len()));
            remote_files.insert(path.clone());
        } else if link_into_remote {
            preview
                .remote_included
                .add(read_volume(&path, metadata.len()));
            remote_files.insert(path.clone());
        } else if preview.links_followed.contains(&path) {
            // A link to a plain local file: local work.
        } else if crate::identity_source::hashing::is_remote(&path) && in_local_archive(&path) {
            let volume = read_volume(&path, metadata.len());
            if !reads_local_archive(row.id) {
                preview.remote_skipped.add(volume);
                preview.local_archive_skipped.add(volume);
                preview.exclusions.push(VerificationExclusion {
                    path,
                    reason: LOCAL_ARCHIVE_NOT_READ.into(),
                });
                continue;
            }
            preview.local_archive_included.add(volume);
            remote_files.insert(path.clone());
        } else if crate::identity_source::hashing::is_remote(&path) {
            if !reads_remote(row.id) {
                preview
                    .remote_skipped
                    .add(read_volume(&path, metadata.len()));
                preview.exclusions.push(VerificationExclusion {
                    path,
                    reason: REMOTE_NOT_READ.into(),
                });
                continue;
            }
            preview
                .remote_included
                .add(read_volume(&path, metadata.len()));
            remote_files.insert(path.clone());
        }
        preview.bytes += metadata.len();
        preview.eligible_games += 1;
        preview.fingerprints.insert(path.clone(), metadata);
        preview.scope.eligible.insert(path, row.id);
    }
    for path in chosen_rows.into_iter().flatten().map(|(_, path)| path) {
        preview.selected_games += 1;
        preview.exclusions.push(VerificationExclusion {
            path,
            reason: "No longer in the library".into(),
        });
    }
    if single.is_some() {
        if preview.selected_games == 0 {
            return Err("This game is no longer in the library. Nothing was checked.".into());
        }
        if let Some(exclusion) = preview.exclusions.first() {
            return Err(format!(
                "This game cannot be checked: {}. Nothing was checked or saved.",
                exclusion.reason
            ));
        }
        if preview.eligible_games != 1 {
            return Err("This game could not be resolved to one file. Nothing was checked.".into());
        }
    }
    // A local descriptor can name a track on remote storage. Reading it is a
    // remote read like any other, so it follows its game.
    let mut mixed = Vec::new();
    for (path, id) in &preview.scope.eligible {
        let Some((_, companions)) = crate::catalogue_reconciliation::descriptor_companions(path)
        else {
            continue;
        };
        let (local, remote): (Vec<PathBuf>, Vec<PathBuf>) = companions
            .into_iter()
            .filter(|file| std::fs::symlink_metadata(file).is_ok_and(|m| m.is_file()))
            .filter(|file| crate::identity_source::hashing::is_remote(file))
            .partition(|file| reads_local_archive(*id) && in_local_archive(file));
        // Tracks in a local archive collection follow their game as local
        // work when such collections are read.
        remote_files.extend(local);
        if remote.is_empty() {
            continue;
        }
        if reads_remote(*id) {
            if !remote_files.contains(path) {
                preview.remote_included.games += 1;
            }
            remote_files.extend(remote);
        } else {
            mixed.push((path.clone(), remote));
        }
    }
    for (path, companions) in mixed {
        preview.scope.eligible.remove(&path);
        preview.eligible_games -= 1;
        if let Some(metadata) = preview.fingerprints.remove(&path) {
            preview.bytes -= metadata.len();
        }
        preview.remote_skipped.add(size_of(&companions));
        preview.exclusions.push(VerificationExclusion {
            path,
            reason: REMOTE_NOT_READ.into(),
        });
    }
    preview.targets = super::sources::audit_targets::catalogue_audit_targets_following(
        preview.scope.eligible.keys().cloned(),
        Path::new("/"),
        RemoteFiles::Only(remote_files),
        &preview.links_followed,
    );
    for path in &preview.targets.files {
        if !preview.fingerprints.contains_key(path) {
            let metadata = std::fs::symlink_metadata(path)
                .map_err(|e| format!("Companion unavailable: {}: {e}", path.display()))?;
            if !metadata.is_file() || path.to_str().is_none() {
                return Err(format!("Unsupported companion: {}", path.display()));
            }
            preview.bytes += metadata.len();
            if preview.targets.remote != RemoteFiles::Only(BTreeSet::new())
                && crate::identity_source::hashing::is_remote(path)
            {
                if in_local_archive(path) {
                    preview.local_archive_included.bytes += metadata.len();
                } else {
                    preview.remote_included.bytes += metadata.len();
                }
            }
            preview.fingerprints.insert(path.clone(), metadata);
        }
    }
    if preview.rows_population {
        let mut saved: Vec<VerificationMember> = Vec::new();
        for id in preview.scope.eligible.values() {
            // A game that can receive a result but is not in the library view
            // cannot be guarded: refuse, never skip it.
            let Some(position) = view.by_id.get(id) else {
                return Err(
                    "A game to be checked is no longer in the library. Nothing was checked.".into(),
                );
            };
            let row = &view.rows[*position];
            saved.push(VerificationMember {
                id: row.id,
                path: row.absolute_path.clone(),
                platform: row.platform.clone(),
            });
        }
        saved.sort();
        preview.scope.saved = Some(saved);
    }
    Ok(preview)
}

#[derive(Clone, Debug, Default)]
pub struct VerificationTotals {
    pub catalogue: String,
    pub catalogue_sha256: String,
    pub unchecked: Vec<VerificationExclusion>,
    pub verified: usize,
    pub no_match: usize,
    pub ambiguous: usize,
    /// Every selected game without a definitive result, whatever the reason.
    pub not_checked: usize,
    /// Those of `not_checked` that were skipped because they are on network
    /// or archive-mounted storage: not read, so neither failed nor unmatched.
    pub remote_skipped: usize,
    /// Of `remote_skipped`: those in local archive collections, skipped only
    /// because reading such collections is switched off.
    pub local_archive_skipped: usize,
    pub errors: usize,
    pub saved: usize,
    pub protected_prior: usize,
    /// The definitive result reached for each library row in this run.
    pub findings: Vec<VerificationFinding>,
    /// Set only for a bounded row set: the save committed, but some results
    /// in it were withheld (their rows are simply still not current).
    pub save_withheld: Option<String>,
    /// The disc-order refresh that follows a successful save. An error here
    /// never undoes the saved evidence.
    pub disc_order: Option<Result<crate::DatDiscOrderOutcome, String>>,
}

/// One confirmed row as a catalogue would record it (see
/// [`VerificationPreview::screen`]). Rows without a definitive projected
/// result are absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenFinding {
    pub path: PathBuf,
    /// Exactly the result a save would record, with its proof (the file
    /// fingerprint taken while it was hashed and the hashes compared).
    pub identity: super::library_identity_summary::PersistedLibraryDatIdentity,
}

/// What [`VerificationPreview::screen`] found: a result for each row the
/// catalogue settles, and why each other row has none.
#[derive(Clone, Debug, Default)]
pub struct Screened {
    pub findings: Vec<ScreenFinding>,
    pub unchecked: Vec<VerificationExclusion>,
    /// Archives at least one of whose members matched this catalogue (one
    /// or several entries), whatever the archive as a whole came to.
    pub member_hits: BTreeSet<PathBuf>,
}

struct Evaluated {
    outcome: DatAuditOutcome,
    projection: super::library_identity_projection::LibraryDatIdentityProjection,
    totals: VerificationTotals,
    member_hits: BTreeSet<PathBuf>,
}

/// A definitive per-row result of one verification run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationFindingKind {
    Verified,
    NoMatch,
    Ambiguous,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationFinding {
    pub path: PathBuf,
    pub kind: VerificationFindingKind,
}

/// The files one preview confirmed, as they were then. Lets a caller name
/// which of them changed after a run refused to save.
#[derive(Clone, Debug)]
pub struct VerificationInputWatch {
    fingerprints: BTreeMap<PathBuf, std::fs::Metadata>,
}

impl VerificationInputWatch {
    /// Confirmed files that are no longer the same object. Metadata only.
    pub fn changed(&self) -> Vec<PathBuf> {
        self.fingerprints
            .iter()
            .filter(|(path, before)| !still_same(path, before))
            .map(|(path, _)| path.clone())
            .collect()
    }
}

impl VerificationPreview {
    /// The confirmed files as previewed (see [`VerificationInputWatch`]).
    pub fn input_watch(&self) -> VerificationInputWatch {
        VerificationInputWatch {
            fingerprints: self.fingerprints.clone(),
        }
    }

    /// Exact physical paths in this confirmed library population (no folder walk).
    pub fn eligible_paths(&self) -> impl Iterator<Item = &Path> {
        self.scope.eligible.keys().map(PathBuf::as_path)
    }

    /// Whether this catalogue simply lists none of the selected files'
    /// formats: nothing is eligible and every exclusion is a format or
    /// support-file reason. Such a catalogue reads nothing and saves nothing,
    /// but it is not a failure, so a run over several catalogues continues.
    /// Any other reason (a missing or unreadable file, an ambiguous path)
    /// keeps the run's ordinary refusal.
    pub fn lists_none_of_these_formats(&self) -> bool {
        self.scope.eligible.is_empty()
            && !self.exclusions.is_empty()
            && self.exclusions.iter().all(|exclusion| {
                matches!(
                    exclusion.reason.as_str(),
                    NOT_IN_CATALOGUE_FORMATS | "Unrelated support file"
                )
            })
    }

    /// Nothing is left to read, and only for reasons that are no failure:
    /// formats the catalogue does not list, or games on network or
    /// archive-mounted storage that this check skips. In a check of given
    /// games any reason a game cannot be read for (it is a folder, it may not
    /// be read, it is gone): each is noted, and the run goes on with the
    /// others. Ending there would end every later run at the same games. Only
    /// where the folder of a missing game is gone too, as when a drive is
    /// disconnected, does the run end: that is no answer about the games.
    fn reads_nothing(&self) -> bool {
        self.lists_none_of_these_formats()
            || (self.rows_population
                && self.scope.eligible.is_empty()
                && !self.exclusions.is_empty()
                && self.exclusions.iter().all(|exclusion| {
                    exclusion.reason != UNAVAILABLE
                        || super::reaudit::its_folder_is_there(&exclusion.path)
                }))
            || (self.scope.eligible.is_empty()
                && self.remote_skipped.games > 0
                && self.exclusions.iter().all(|exclusion| {
                    matches!(
                        exclusion.reason.as_str(),
                        NOT_IN_CATALOGUE_FORMATS
                            | "Unrelated support file"
                            | REMOTE_NOT_READ
                            | LOCAL_ARCHIVE_NOT_READ
                    )
                }))
    }

    /// Lets this check read the game the library link at `path` leads to on
    /// network storage the person asked to have read, or says in plain words
    /// why it cannot be. Asks the mount within a bounded time, never the game.
    fn allow_remote_link(&mut self, path: &Path) -> Result<(), String> {
        use crate::safe_read::library_link_cause;
        use crate::scan_links::{BrokenLinkCause, library_link_roots};
        match library_link_cause(path, &library_link_roots(path)) {
            None => Ok(()),
            Some(BrokenLinkCause::NotChecked { mount }) => {
                let asked = library_link_roots(path).with_remote_mounts_allowed([&mount]);
                match library_link_cause(path, &asked) {
                    None => {
                        self.link_mounts_allowed.insert(mount);
                        Ok(())
                    }
                    Some(cause) => Err(cause.label()),
                }
            }
            Some(cause) => Err(cause.label()),
        }
    }

    /// The honest result of [`Self::reads_nothing`]: the
    /// catalogue is confirmed unchanged and every selected game is reported
    /// not checked with its reason. Nothing is read or saved.
    fn nothing_to_read(&self, cancel: &AtomicBool) -> Result<VerificationTotals, String> {
        self.validate_inputs(cancel)?;
        Ok(VerificationTotals {
            catalogue: format!(
                "{} · version {}",
                self.catalogue_name,
                self.version.as_deref().unwrap_or("not stated")
            ),
            catalogue_sha256: self.sha256.clone(),
            unchecked: self.exclusions.clone(),
            not_checked: self.selected_games,
            remote_skipped: self.remote_skipped.games,
            local_archive_skipped: self.local_archive_skipped.games,
            ..Default::default()
        })
    }

    fn validate_inputs(&self, cancel: &AtomicBool) -> Result<(), String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled. No verification results saved.".into());
        }
        if digest(&self.catalogue_path)? != self.sha256 {
            return Err("Catalogue bytes changed. Preview again; no results saved.".into());
        }
        for (path, before) in &self.fingerprints {
            if !still_same(path, before) {
                return Err(format!(
                    "File changed after preview: {}. Preview again; no results saved.",
                    path.display()
                ));
            }
        }
        Ok(())
    }

    /// Hash exactly the confirmed files, using a private immutable DAT snapshot.
    /// Saving revalidates membership transactionally and never runs discovery.
    pub fn execute(
        self,
        trusted: &TrustedRoots,
        cancel: &AtomicBool,
        progress: &dyn Fn(DatAuditProgress),
    ) -> Result<VerificationTotals, String> {
        if self.reads_nothing() {
            return self.nothing_to_read(cancel);
        }
        let evaluated =
            self.evaluate(trusted, cancel, progress, AuditCacheConfig::Disabled, true)?;
        self.persist(evaluated)
    }

    /// [`Self::execute`] for a person who asked for the check: every disc is
    /// read, and no read kept from an earlier check stands in for it.
    pub fn execute_reading_afresh(
        self,
        trusted: &TrustedRoots,
        cancel: &AtomicBool,
        progress: &dyn Fn(DatAuditProgress),
    ) -> Result<VerificationTotals, String> {
        let _afresh = super::chd_track_audit::ReadingAfresh::begin();
        self.execute(trusted, cancel, progress)
    }

    /// [`Self::execute`], but saves nothing unless every confirmed row reads
    /// exactly as `expected` says (the same result, from the same file
    /// object and content, as an earlier [`Self::screen`]). A row without a
    /// result, or with another one, refuses the whole save.
    pub fn execute_expecting(
        self,
        trusted: &TrustedRoots,
        cancel: &AtomicBool,
        progress: &dyn Fn(DatAuditProgress),
        expected: &dyn Fn(
            &Path,
            &super::library_identity_summary::PersistedLibraryDatIdentity,
        ) -> bool,
    ) -> Result<VerificationTotals, String> {
        self.execute_expecting_with(
            trusted,
            cancel,
            progress,
            expected,
            AuditCacheConfig::Disabled,
        )
    }

    /// [`Self::execute_expecting`] that does not read a game whose saved
    /// checksum stands in for the read ([`super::saved_checksum`]): loose
    /// files from `hash_cache`, files inside archives from what is kept
    /// beside it. Such a result keeps the date of the read and is marked as
    /// saved without one. Every other game is read as before.
    pub fn execute_expecting_reusing(
        self,
        trusted: &TrustedRoots,
        cancel: &AtomicBool,
        progress: &dyn Fn(DatAuditProgress),
        expected: &dyn Fn(
            &Path,
            &super::library_identity_summary::PersistedLibraryDatIdentity,
        ) -> bool,
        hash_cache: &Path,
    ) -> Result<VerificationTotals, String> {
        let _kept = hash_cache
            .parent()
            .map(super::sources::archive_reads::Screening::begin_keeping);
        self.execute_expecting_with(
            trusted,
            cancel,
            progress,
            expected,
            AuditCacheConfig::ForSaving(hash_cache.to_path_buf()),
        )
    }

    fn execute_expecting_with(
        self,
        trusted: &TrustedRoots,
        cancel: &AtomicBool,
        progress: &dyn Fn(DatAuditProgress),
        expected: &dyn Fn(
            &Path,
            &super::library_identity_summary::PersistedLibraryDatIdentity,
        ) -> bool,
        cache: AuditCacheConfig,
    ) -> Result<VerificationTotals, String> {
        if self.reads_nothing() {
            return self.nothing_to_read(cancel);
        }
        // No library read here before the audit: the save below checks the
        // library's membership against this preview inside its own write
        // transaction ([`VerificationScope::validate`]), which is the check
        // that counts. Reading the whole library again first only failed
        // earlier, and cost a read of it for every catalogue saved.
        let evaluated = self.evaluate(trusted, cancel, progress, cache, false)?;
        for path in self.scope.eligible.keys() {
            let read = evaluated
                .projection
                .items
                .iter()
                .find(|item| Path::new(&item.local_path) == path);
            if !read.is_some_and(|item| expected(path, &item.identity)) {
                return Err(format!(
                    "{} read differently when saved than when it was checked. Nothing was saved from this catalogue.",
                    path.display()
                ));
            }
        }
        self.persist(evaluated)
    }

    fn persist(&self, evaluated: Evaluated) -> Result<VerificationTotals, String> {
        let Evaluated {
            outcome,
            mut totals,
            ..
        } = evaluated;
        let mut db = Database::open_or_create(&self.database_path).map_err(|e| e.to_string())?;
        let saved = db
            .persist_scoped_library_dat_verification(&outcome, &self.scope)
            .map_err(|e| e.to_string())?;
        if saved.refused.is_some()
            || saved.unassociated != 0
            || saved.ambiguous != 0
            || saved.negative_platform_unproven_skipped != 0
            || saved.platform_refused != 0
        {
            // The transaction has committed. A whole-system or one-game
            // check reports that as an error, as it always has. A bounded
            // row set must not: its caller would take "error" to mean
            // nothing was saved, read the set again and stop at it forever.
            // A no-match from a catalogue that covers only part of the
            // game's system (an add-on catalogue a person chose) is not
            // saved by design: it says nothing against the file. On its own
            // that is a finished check with an explanation, not a failure.
            let only_inapplicable_no_matches = saved.refused.is_none()
                && saved.unassociated == 0
                && saved.ambiguous == 0
                && saved.platform_refused == 0;
            if only_inapplicable_no_matches {
                totals.save_withheld = Some(format!(
                    "{} \"no catalogue match\" result{} not saved: this catalogue lists only part of this system's games, so a game missing from it is not evidence against the file.",
                    saved.negative_platform_unproven_skipped,
                    if saved.negative_platform_unproven_skipped == 1 {
                        " was"
                    } else {
                        "s were"
                    }
                ));
            } else if !self.rows_population {
                return Err(format!("Verification save was incomplete: {saved:?}"));
            } else {
                totals.save_withheld = Some(format!(
                    "Some results in this set were not saved ({} refused, {} not tied to one library row, {} negative results that do not apply to the game's system, {} results refused for the game's system{})",
                    usize::from(saved.refused.is_some()),
                    saved.unassociated + saved.ambiguous,
                    saved.negative_platform_unproven_skipped,
                    saved.platform_refused,
                    saved
                        .platform_refusals
                        .reasons()
                        .into_iter()
                        .map(|(count, reason)| format!("; {count}: {reason}"))
                        .collect::<String>()
                ));
            }
        }
        totals.saved = saved.inserted + saved.updated;
        // A check of one game that settled nothing is remembered with its
        // reason, as the background check does for its games: the game was
        // checked, and its page has to say so. Only an answer: a read that
        // failed is not one, and a note of it would keep the background check
        // away from the game for a day. (A re-check of rows records its own
        // reasons.)
        if self.single_game && !self.rows_population {
            let notes: Vec<_> = totals
                .unchecked
                .iter()
                .filter(|one| super::reaudit::reason_is_definitive(&one.reason))
                .filter_map(|one| {
                    let row = self.scope.eligible.get(&one.path)?;
                    Some((*row, one.path.clone(), one.reason.clone()))
                })
                .collect();
            let answered = super::dim_contents::answer_digest(&self.platform, &self.sha256);
            if let Err(error) =
                db.record_dat_recheck_attempts(&self.scope.source_id, Some(&answered), &notes)
            {
                totals.save_withheld.get_or_insert(format!(
                    "That this game was checked could not be saved: {error}"
                ));
            }
        }
        totals.protected_prior = saved.skipped_protected_prior_result;
        // The disc-order rebuild reads and rewrites every release in the
        // library, so a one-game check leaves it to the next platform check.
        totals.disc_order =
            (!self.single_game).then(|| db.refresh_dat_disc_order(0).map_err(|e| e.to_string()));
        Ok(totals)
    }

    /// Exactly what [`Self::execute`] would conclude for each confirmed row,
    /// by the same audit, filtering and projection, but nothing is saved and
    /// the library membership is not compared (a save compares it again).
    /// Loose-file hashes may come from `hash_cache`, a run-private cache file,
    /// so screening several catalogues reads each loose file once; a save
    /// ([`Self::execute`]) always hashes afresh.
    pub fn screen(
        &self,
        trusted: &TrustedRoots,
        cancel: &AtomicBool,
        hash_cache: &Path,
    ) -> Result<Screened, String> {
        if self.reads_nothing() {
            let totals = self.nothing_to_read(cancel)?;
            return Ok(Screened {
                findings: Vec::new(),
                unchecked: totals.unchecked,
                member_hits: BTreeSet::new(),
            });
        }
        let evaluated = self.evaluate(
            trusted,
            cancel,
            &|_| {},
            AuditCacheConfig::At(hash_cache.to_path_buf()),
            false,
        )?;
        Ok(Screened {
            findings: evaluated
                .projection
                .items
                .into_iter()
                .filter(|item| {
                    self.scope
                        .eligible
                        .contains_key(Path::new(&item.local_path))
                })
                .map(|item| ScreenFinding {
                    path: PathBuf::from(item.local_path),
                    identity: item.identity,
                })
                .collect(),
            unchecked: evaluated.totals.unchecked,
            member_hits: evaluated.member_hits,
        })
    }

    fn evaluate(
        &self,
        trusted: &TrustedRoots,
        cancel: &AtomicBool,
        progress: &dyn Fn(DatAuditProgress),
        cache: AuditCacheConfig,
        check_membership: bool,
    ) -> Result<Evaluated, String> {
        self.validate_inputs(cancel)?;
        #[cfg(test)]
        if self.scope.eligible.keys().any(|path| tests::fails(path)) {
            return Err("the audit failed".into());
        }
        // A check of chosen games compares only the games it saves, inside the
        // save's own transaction: no read of the whole library first.
        if check_membership && self.scope.saved.is_none() {
            let db = Database::open_read_only(&self.database_path).map_err(|e| e.to_string())?;
            let rows = db
                .load_archives_without_reports()
                .map_err(|e| e.to_string())?;
            if membership(&rows) != *self.scope.members {
                return Err("Library membership changed. Preview again.".into());
            }
        }
        let mut population = self.targets.clone();
        population.catalogue_rows_unavailable += self
            .exclusions
            .iter()
            .filter(|e| e.reason == UNAVAILABLE)
            .count();
        let targets = AuditTargets::Catalogue(population);
        // A followed game link is opened by the reading rules the scanner and
        // launching use for library links ([`TrustedRoots::with_library_links`]):
        // a regular file anywhere except the refused places, through a remote
        // mount only where the person asked for the game and it still answers.
        // Nothing is ever written through it.
        let with_links;
        let trusted = if self.links_followed.is_empty() {
            trusted
        } else {
            with_links = TrustedRoots::from_paths(
                trusted.roots().iter().cloned().chain(
                    self.links_followed
                        .iter()
                        .filter_map(|link| link.parent().map(Path::to_path_buf)),
                ),
            )
            .with_remote_mounts_allowed(&self.link_mounts_allowed);
            &with_links
        };
        let mut outcome =
            run_dat_audit_with_targets(&self.request, trusted, cancel, progress, cache, &targets)
                .map_err(|e| e.to_string())?;
        // (The audit itself saw only the frozen copy.)
        outcome.downloaded_disks = self.downloaded_disks.clone();
        // Archives whose proof and contents an earlier run kept: unread now.
        outcome
            .cache
            .reused_reads
            .extend(super::sources::archive_reads::taken_from_earlier_runs());
        // A same-system catalogue may cover only TAP, for example. Decoded ZIP
        // members in other representations cannot authorize a negative identity.
        let incomplete_coverage: BTreeSet<_> = outcome
            .archives
            .iter()
            .filter(|a| {
                a.members.iter().any(|m| {
                    m.verdict.as_ref().is_some_and(|v| {
                        !matches!(
                            v,
                            super::audit::AuditVerdict::NotInDat
                                | super::audit::AuditVerdict::NoUsableEvidence
                        )
                    })
                }) || !a.members.iter().any(|m| {
                    self.negative_formats
                        .contains(&ext(Path::new(&m.evidence.member_name_display)))
                }) || a.members.iter().any(|m| {
                    let extension = ext(Path::new(&m.evidence.member_name_display));
                    !self.negative_formats.contains(&extension)
                        && !crate::ingestion::discovery::is_known_non_game_extension(&extension)
                })
            })
            .map(|a| a.archive_path.to_string_lossy().into_owned())
            .collect();
        let unhashed: BTreeSet<_> = outcome.unhashed.iter().map(|f| f.path.as_str()).collect();
        // Only a game that would get "no usable evidence" is asked for: any
        // other verdict came from what was read. A .rar has no verdict of its
        // own here, only what is in it has: every file, or something was not
        // read.
        let with_verdict: BTreeSet<&Path> = outcome
            .report
            .entries
            .iter()
            .filter(|e| !matches!(e.verdict, super::audit::AuditVerdict::NoUsableEvidence))
            .map(|e| Path::new(&e.local_path))
            .chain(
                outcome
                    .archives
                    .iter()
                    .filter(|a| a.completion == super::archive::ArchivePassCompletion::Complete)
                    .filter(|a| {
                        !a.members.is_empty() && a.members.iter().all(|m| m.verdict.is_some())
                    })
                    .map(|a| a.archive_path.as_path()),
            )
            .collect();
        let read_failed: BTreeMap<PathBuf, &'static str> = outcome
            .archives
            .iter()
            .filter(|archive| {
                let path = archive.archive_path.as_path();
                self.scope.eligible.contains_key(path)
                    && !with_verdict.contains(path)
                    && !path.to_str().is_some_and(|path| unhashed.contains(path))
            })
            .filter_map(|archive| {
                Some((archive.archive_path.clone(), read_failed(archive, cancel)?))
            })
            .collect();
        let rvz_without_answer: BTreeSet<PathBuf> = outcome
            .report
            .entries
            .iter()
            .filter(|e| matches!(e.verdict, super::audit::AuditVerdict::NoUsableEvidence))
            .map(|e| PathBuf::from(&e.local_path))
            .filter(|path| super::rvz_disc::is_rvz(path))
            .collect();
        outcome.report.entries.retain(|e| {
            // Companion hashes already fed the whole-disc judgement above.
            // They are evidence for that game, not additional Library games.
            if !self.scope.eligible.contains_key(Path::new(&e.local_path)) {
                return false;
            }
            let rvz = super::rvz_disc::is_rvz(Path::new(&e.local_path));
            // A disc that could not be read gets its own reason below, never
            // "nothing to compare with".
            if rvz && matches!(e.verdict, super::audit::AuditVerdict::NoUsableEvidence) {
                return false;
            }
            // Existing exact/member positives stand. A definitive negative is
            // unavailable when either the content representation or any relevant
            // catalogue hashes could not be compared by this engine.
            !unhashed.contains(e.local_path.as_str())
                && !read_failed.contains_key(Path::new(&e.local_path))
                && (!matches!(e.verdict, super::audit::AuditVerdict::NotInDat)
                    || (!incomplete_coverage.contains(&e.local_path)
                        && (self
                            .negative_formats
                            .contains(&ext(Path::new(&e.local_path)))
                            // The whole disc was read and compared as the
                            // `.iso` it is.
                            || (rvz && self.negative_formats.contains("iso"))
                            || outcome
                                .archives
                                .iter()
                                .any(|a| a.archive_path == Path::new(&e.local_path)))))
        });
        outcome.dat_path = self.catalogue_path.to_string_lossy().into_owned();
        self.validate_inputs(cancel)?;
        let mut projection = project_dat_audit_for_library_identity(
            &outcome,
            crate::dat::saved_checksum::NO_READ_DATE,
        )
        .map_err(|e| e.to_string())?;
        // What a screen keeps about a game (a "listed in none" record) says
        // when EmuWiz read the file, so that its checksum can stand in for a
        // read later ([`crate::dat::saved_checksum`]). Only a date this run
        // or an earlier read recorded; where there is none it stays undated.
        for item in &mut projection.items {
            let read = outcome
                .cache
                .reused_reads
                .get(&item.local_path)
                .cloned()
                .or_else(|| {
                    outcome
                        .cache
                        .read_dates
                        .get(&item.local_path)
                        .cloned()
                        .flatten()
                });
            if let Some(read) = read {
                item.identity.audited_at = read;
            }
        }
        let mut totals = VerificationTotals {
            catalogue: format!(
                "{} · version {}",
                self.catalogue_name,
                self.version.as_deref().unwrap_or("not stated")
            ),
            catalogue_sha256: self.sha256.clone(),
            unchecked: self.exclusions.clone(),
            not_checked: self.selected_games,
            remote_skipped: self.remote_skipped.games,
            local_archive_skipped: self.local_archive_skipped.games,
            ..Default::default()
        };
        let mut definitive = BTreeSet::new();
        for item in &projection.items {
            match &item.identity.verification_state {
                DatVerificationState::VerifiedSingleMatch { .. } => {
                    totals.verified += 1;
                    totals.findings.push(VerificationFinding {
                        path: PathBuf::from(&item.local_path),
                        kind: VerificationFindingKind::Verified,
                    });
                    totals.not_checked -= 1;
                    definitive.insert(item.local_path.as_str());
                }
                DatVerificationState::NoMatch => {
                    totals.no_match += 1;
                    totals.findings.push(VerificationFinding {
                        path: PathBuf::from(&item.local_path),
                        kind: VerificationFindingKind::NoMatch,
                    });
                    totals.not_checked -= 1;
                    definitive.insert(item.local_path.as_str());
                }
                DatVerificationState::AmbiguousMultipleCandidates { .. }
                | DatVerificationState::Conflicting { .. } => {
                    totals.ambiguous += 1;
                    totals.findings.push(VerificationFinding {
                        path: PathBuf::from(&item.local_path),
                        kind: VerificationFindingKind::Ambiguous,
                    });
                    totals.not_checked -= 1;
                    definitive.insert(item.local_path.as_str());
                }
                _ => {}
            }
        }
        for path in self
            .scope
            .eligible
            .keys()
            .filter(|p| !definitive.contains(p.to_string_lossy().as_ref()))
        {
            let reason = if let Some(failure) =
                outcome.unhashed.iter().find(|f| Path::new(&f.path) == path)
            {
                format!("Could not read content: {}", failure.detail)
            } else if let Some(why) = read_failed.get(path) {
                (*why).into()
            } else if let Some(archive) = outcome.archives.iter().find(|a| a.archive_path == *path)
            {
                if archive.completion != super::archive::ArchivePassCompletion::Complete
                    || archive.members.iter().any(|m| {
                        !matches!(
                            m.evidence.status,
                            super::archive::ArchiveMemberStatus::HashComplete
                                | super::archive::ArchiveMemberStatus::EmptyFile
                        )
                    })
                {
                    archive_not_read(path, archive)
                } else if let Some(why) = arcade_machine_set_reason(&outcome, archive) {
                    why
                } else if super::library_identity_projection::only_exact_members(archive) {
                    EXACT_NOT_WHOLE.into()
                } else {
                    MEMBERS_WITHOUT_RESULT.into()
                }
            } else if rvz_without_answer.contains(path) {
                use super::chd_track_audit::{NoDisc, known_unreadable};
                match known_unreadable(path) {
                    Some(NoDisc::Unreadable) => super::rvz_disc::NOT_READ,
                    Some(NoDisc::NotSupported) => super::rvz_disc::NOT_SUPPORTED,
                    None => "Could not read content: the file could not be read now",
                }
                .into()
            } else {
                NO_DEFINITIVE_RESULT.into()
            };
            totals.unchecked.push(VerificationExclusion {
                path: path.clone(),
                reason,
            });
        }
        let mut error_paths: BTreeSet<String> =
            outcome.unhashed.iter().map(|f| f.path.clone()).collect();
        for archive in &outcome.archives {
            if archive.completion != super::archive::ArchivePassCompletion::Complete
                || archive.members.iter().any(|m| {
                    matches!(
                        m.evidence.status,
                        super::archive::ArchiveMemberStatus::Corrupt { .. }
                    )
                })
            {
                error_paths.insert(archive.archive_path.to_string_lossy().into_owned());
            }
        }
        totals.errors = error_paths.len();
        let member_hits = outcome
            .archives
            .iter()
            .filter(|a| {
                a.members.iter().any(|m| {
                    m.verdict.as_ref().is_some_and(|v| {
                        !matches!(
                            v,
                            super::audit::AuditVerdict::NotInDat
                                | super::audit::AuditVerdict::NoUsableEvidence
                        )
                    })
                })
            })
            .map(|a| a.archive_path.clone())
            .collect();
        Ok(Evaluated {
            outcome,
            projection,
            totals,
            member_hits,
        })
    }
}

// Why an archive was not read. None of them is an answer about the file, so the
// game is tried again.
const STORAGE_FAILED: &str = "Could not read content: its drive or folder stopped answering";
const NOT_ALLOWED: &str = "Could not read content: EmuWiz is not allowed to read this file";
pub(super) const TOOK_TOO_LONG: &str = "Could not read content: opening it took too long";
const CHANGED_OR_GONE: &str =
    "Could not read content: the file changed, or its drive stopped answering, during the read";

/// Why an archive was not read, when that lies in the reading and not in what
/// is in it. A drive that goes away can still answer for the file's size and
/// date, and the readers report that as a damaged archive, some of them
/// without its cause: such a file is then read through once more. One that is
/// locked, of an unknown kind or too large is never read for this.
fn read_failed(
    archive: &super::sources::audit_run::DatArchiveAudit,
    cancel: &AtomicBool,
) -> Option<&'static str> {
    use super::archive::{ArchiveMemberStatus, ArchivePassCompletion, ArchivePassStopReason};
    let mut causes = Vec::new();
    match &archive.completion {
        ArchivePassCompletion::Incomplete {
            reason: ArchivePassStopReason::OuterFileChanged,
        } => return Some(CHANGED_OR_GONE),
        ArchivePassCompletion::Incomplete {
            reason:
                ArchivePassStopReason::SourceError { detail }
                | ArchivePassStopReason::MemberRefused {
                    status: ArchiveMemberStatus::Corrupt { detail },
                    ..
                },
        } => causes.push(detail),
        _ => {}
    }
    causes.extend(
        archive
            .members
            .iter()
            .filter_map(|m| match &m.evidence.status {
                ArchiveMemberStatus::Corrupt { detail } => Some(detail),
                _ => None,
            }),
    );
    let too_many = super::archive::limits::too_many_files();
    causes.retain(|detail| {
        !["Encrypted", "Unsupported", "RefusedLimits"]
            .iter()
            .any(|answer| detail.starts_with(answer))
            && **detail != too_many
    });
    if causes.is_empty() {
        return None;
    }
    let says = |one: &dyn Fn(&str) -> bool| causes.iter().any(|detail| one(detail.as_str()));
    if says(&super::sources::archive_reads::timed_out) {
        return Some(TOOK_TOO_LONG);
    }
    // How an error of the operating system reads, shown and in debug form.
    if says(&|detail| detail.contains("(os error 13)") || detail.contains("Os { code: 13,")) {
        return Some(NOT_ALLOWED);
    }
    if says(&|detail| detail.contains("(os error ") || detail.contains("Os { code")) {
        return Some(STORAGE_FAILED);
    }
    super::sources::archive_reads::read_through(
        &archive.archive_path,
        archive.outer_identity.as_ref(),
        || reads_through(&archive.archive_path, cancel),
    )
}

/// Reads the whole file: `Ok(None)` when that works, `Ok(Some(why))` when it
/// does not, `Err` when it was cancelled.
fn reads_through(path: &Path, cancel: &AtomicBool) -> Result<Option<&'static str>, ()> {
    use std::io::{ErrorKind, Read};
    #[cfg(test)]
    if tests::STORAGE_AWAY.with(std::cell::Cell::get) {
        return Ok(Some(STORAGE_FAILED));
    }
    let why = |error: std::io::Error| match error.kind() {
        ErrorKind::PermissionDenied => Ok(Some(NOT_ALLOWED)),
        _ => Ok(Some(STORAGE_FAILED)),
    };
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) => return why(error),
    };
    let mut buffer = vec![0; 1 << 20];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(());
        }
        match file.read(&mut buffer) {
            Ok(0) => return Ok(None),
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return why(error),
        }
    }
}

/// The file is shorter than its own header or directory says.
pub const INCOMPLETE_DOWNLOAD: &str = "Incomplete: the end of the file that lists its contents is missing or shorter than its header says, as when a download did not finish or a copy was cut short. Nothing was changed";
/// It could not be unpacked, and it is as long as it says.
pub const DAMAGED_ARCHIVE: &str = "Damaged: its list of contents is intact, but a file inside could not be unpacked. Nothing was changed";
/// A kind of archive or packing EmuWiz does not read.
pub const UNSUPPORTED_FORMAT: &str =
    "Not supported: it is encrypted or packed in a way EmuWiz does not read";

/// Why an archive has no result, in the words the list of games shows, once
/// [`read_failed`] has found that the reading itself was not the cause (a
/// drive that stopped answering, a timeout, a file that changed: those are
/// the temporary read failures). The owner's other three cases are kept apart
/// here (2026-12-29): incomplete, damaged, not supported. Whether a file is shorter than it says
/// is the one test of [`crate::package_kind::is_shorter_than_it_says`]; it
/// cannot tell a ZIP cut short from one damaged at its end, and it is only
/// asked once the unpacking has failed.
fn archive_not_read(path: &Path, archive: &super::sources::audit_run::DatArchiveAudit) -> String {
    use super::archive::{
        ArchiveMemberStatus as Member, ArchivePassCompletion, ArchivePassStopReason as Stop,
    };
    let too_many = super::archive::limits::too_many_files();
    let reason = match &archive.completion {
        ArchivePassCompletion::Incomplete { reason } => Some(reason),
        ArchivePassCompletion::Complete => None,
    };
    if let Some(Stop::SourceError { detail }) = reason
        && *detail == too_many
    {
        return too_many;
    }
    if crate::package_kind::is_shorter_than_it_says(path) {
        return INCOMPLETE_DOWNLOAD.into();
    }
    let unsupported_member = archive.members.iter().any(|member| {
        matches!(
            member.evidence.status,
            Member::Encrypted | Member::UnsupportedCodec { .. }
        )
    });
    let unsupported_source = matches!(
        reason,
        Some(Stop::SourceError { detail })
            if detail.starts_with("Encrypted") || detail.starts_with("Unsupported")
    ) || matches!(
        reason,
        Some(Stop::MemberRefused {
            status: Member::Encrypted | Member::UnsupportedCodec { .. },
            ..
        })
    );
    if unsupported_member || unsupported_source {
        return UNSUPPORTED_FORMAT.into();
    }
    let corrupt_member = archive
        .members
        .iter()
        .any(|member| matches!(member.evidence.status, Member::Corrupt { .. }));
    let corrupt_source = matches!(
        reason,
        Some(Stop::SourceError { detail }) if detail.starts_with("Corrupt")
    ) || matches!(
        reason,
        Some(Stop::MemberRefused {
            status: Member::Corrupt { .. },
            ..
        })
    );
    if corrupt_member || corrupt_source {
        return DAMAGED_ARCHIVE.into();
    }
    "Archive content was unreadable, unsupported or incompletely inspected".into()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "library_verification/recognition_tests.rs"]
mod recognition_tests;
