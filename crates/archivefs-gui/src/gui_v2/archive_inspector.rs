//! Native v2 presentation for the existing read-only archive evidence.
//!
//! This module only adapts bounded metadata from the core archive readers. It
//! never extracts a member, writes an archive, or opens the legacy interface.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use archivefs_core::dat::archive::{
    ArchiveMemberSourceError,
    limits::ArchiveLimits,
    rar::{RarError, RarProvider},
    sevenz::SevenZArchiveSource,
    zip_preflight::{ZipPreflightError, preflight_zip, reads_to_its_end},
};
use archivefs_core::dat::library_identity_summary::{
    DatAuditCompleteness, DatProvenanceFreshness, DatVerificationState, DiscFileState,
    PersistedLibraryDatIdentity,
};
use archivefs_core::ingestion::ArchiveFormat;
use archivefs_core::{
    InspectorEntry, InspectorEntryClassification, InspectorEntryKind, InspectorReport,
    inspect_archive,
};
use eframe::egui;

const MEMBER_LIMIT: usize = 50_000;
const RAR_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArchiveInspectorTarget {
    pub(crate) game_id: Option<i64>,
    pub(crate) title: String,
    pub(crate) path: PathBuf,
    pub(crate) media: String,
    pub(crate) platform: String,
    /// The size the library recorded for the file: shown before a person
    /// agrees to read a game that lives on remote storage.
    pub(crate) stored_size: Option<u64>,
}

#[derive(Clone, Debug)]
struct ArchiveInspection {
    report: InspectorReport,
    format: ArchiveFormat,
    listed_logical_size: Option<u64>,
    dat_markers: Vec<Option<DatMarker>>,
    physical_zip_listing: bool,
    /// Read from remote storage because the person agreed: never refreshed
    /// on its own, so it is never downloaded twice.
    remote_read: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DatMarker {
    current: bool,
    source: String,
    algorithm: String,
    hash: String,
}

enum Status {
    Idle,
    Loading {
        target: ArchiveInspectorTarget,
        receiver: Receiver<Result<ArchiveInspection, Failure>>,
    },
    Ready {
        target: ArchiveInspectorTarget,
        inspection: ArchiveInspection,
        checked_at: Instant,
    },
    /// Reading a game from remote storage the person agreed to. Cancel stops it.
    LoadingRemote {
        target: ArchiveInspectorTarget,
        receiver: Receiver<Result<ArchiveInspection, Failure>>,
        cancel: std::sync::Arc<AtomicBool>,
    },
    /// The game is a link into remote storage: nothing is read until the
    /// person agrees, with the size shown first.
    AskRemote {
        target: ArchiveInspectorTarget,
        mount: PathBuf,
        failure: Failure,
    },
    Error {
        target: ArchiveInspectorTarget,
        failure: Failure,
    },
}

/// A failed inspection: plain-language `message` for the primary UI and the
/// raw error text kept only for the Technical details disclosure.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Failure {
    message: String,
    technical: String,
    /// Set when the game is a link into remote storage that was not read:
    /// the mount, so the page can offer to read it on the person's say-so.
    remote: Option<PathBuf>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            technical: message.clone(),
            message,
            remote: None,
        }
    }
}

impl Failure {
    /// A raw lower-level error (for example the ZIP reader's) kept out of the
    /// primary text: plain advice up front, the raw text under Technical details.
    fn unreadable(raw: String) -> Self {
        Self {
            technical: raw,
            remote: None,
            message: "EmuWiz could not inspect this archive. Check that its drive is connected and the file is accessible, then try again.".into(),
        }
    }
}

fn sevenz_failure(error: &ArchiveMemberSourceError) -> Failure {
    use ArchiveMemberSourceError::*;
    let message = match error {
        Cancelled => "The inspection was cancelled.",
        Open { .. } => "This 7z archive could not be opened.",
        Corrupt { .. } => "This 7z archive looks damaged or incomplete.",
        Encrypted => "This 7z archive is password-protected, so its contents can't be listed.",
        Unsupported { .. } => "This 7z archive uses a feature EmuWiz can't read.",
        RefusedLimits { .. } => "This 7z archive is too large or complex to inspect safely.",
    };
    Failure {
        message: message.into(),
        technical: format!("7z inspection refused this archive: {error:?}"),
        remote: None,
    }
}

fn rar_failure(error: &RarError) -> Failure {
    use RarError::*;
    let message: String = match error {
        BackendNotFound | BackendUnavailable { .. } => {
            "RAR support isn't available on this computer, so this archive can't be listed.".into()
        }
        Timeout => "Reading this RAR archive took too long.".into(),
        EncryptedArchive => {
            "This RAR archive is password-protected, so its contents can't be listed.".into()
        }
        InvalidSignature | CorruptArchive { .. } => {
            "This RAR archive looks damaged or incomplete.".into()
        }
        UnsupportedArchive { .. } => "This RAR archive uses a feature EmuWiz can't read.".into(),
        ProcessOutputLimit { .. } | OutputLimitExceeded { .. } | MemberTooLarge { .. } => {
            "This RAR archive is too large or complex to inspect safely.".into()
        }
        // The external RAR-capable tool reported a failure. The exit code
        // (when the tool provides one) is useful on its own; no Debug form.
        BackendFailure { status, .. } => format!(
            "The RAR-capable tool on this system reported a failure{}.",
            status.map_or_else(String::new, |code| format!(" (exit code {code})"))
        ),
        // EmuWiz could not prove what this archive actually contains, so it
        // refused rather than guess - a deliberate safety behaviour, not a
        // parsing bug.
        AmbiguousListing { .. } => {
            "EmuWiz could not safely determine this archive's contents, so it refused to guess."
                .into()
        }
        DuplicatePath { path } => format!(
            "This RAR archive lists \"{path}\" more than once, so it was refused for safety."
        ),
        _ => "This RAR archive could not be read.".into(),
    };
    Failure {
        message,
        technical: format!("RAR inspection refused this archive: {error:?}"),
        remote: None,
    }
}

pub(crate) struct ArchiveInspectorPageState {
    status: Status,
    rows: Option<(std::sync::Weak<super::library::Library>, Vec<InspectorRow>)>,
}

impl Default for ArchiveInspectorPageState {
    fn default() -> Self {
        Self {
            status: Status::Idle,
            rows: None,
        }
    }
}

/// One physical archive in the inspector list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InspectorRow {
    pub(crate) id: i64,
    pub(crate) title: String,
    pub(crate) media: String,
    /// Set only when two different files would otherwise look identical.
    pub(crate) location: Option<String>,
}

/// Lists each physical archive once. Catalogue rows that point at the same
/// file (for example two overlapping source folders) collapse to the first
/// row; distinct files stay distinct, and are told apart by location when
/// their titles collide. Pure and read-only apart from resolving paths.
pub(crate) fn inspector_rows(games: &[super::library::Game]) -> Vec<InspectorRow> {
    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<(InspectorRow, PathBuf)> = Vec::new();
    for game in games {
        if !is_supported_archive(&game.archive.archive_kind) {
            continue;
        }
        let path = &game.archive.absolute_path;
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        if !seen.insert(canonical.clone()) {
            continue;
        }
        rows.push((
            InspectorRow {
                id: game.archive.id,
                title: game.title.clone(),
                media: super::library::media_kind_label(&game.archive.archive_kind).to_string(),
                location: None,
            },
            canonical,
        ));
    }
    let mut counts = std::collections::HashMap::<(String, String), usize>::new();
    for (row, _) in &rows {
        *counts
            .entry((row.title.clone(), row.media.clone()))
            .or_default() += 1;
    }
    for (row, path) in &mut rows {
        if counts[&(row.title.clone(), row.media.clone())] > 1 {
            row.location = Some(
                path.parent()
                    .and_then(|parent| parent.file_name())
                    .map(|name| format!("in {}", name.to_string_lossy()))
                    .unwrap_or_else(|| path.display().to_string()),
            );
        }
    }
    // A short folder name can still collide (for example two `PS1` folders
    // under different parents). Rows that remain identical fall back to the
    // full folder so distinct files are always distinguishable.
    let mut label_counts = std::collections::HashMap::<(String, String, String), usize>::new();
    for (row, _) in &rows {
        if let Some(location) = &row.location {
            *label_counts
                .entry((row.title.clone(), row.media.clone(), location.clone()))
                .or_default() += 1;
        }
    }
    for (row, path) in &mut rows {
        let collides = row.location.as_ref().is_some_and(|location| {
            label_counts[&(row.title.clone(), row.media.clone(), location.clone())] > 1
        });
        if collides {
            row.location = Some(format!(
                "in {}",
                path.parent().unwrap_or(path.as_path()).display()
            ));
        }
    }
    rows.into_iter().map(|(row, _)| row).collect()
}

impl ArchiveInspectorPageState {
    /// Rows for the current library snapshot, recomputed only when the
    /// snapshot changes so re-entering the page never re-scans or accumulates.
    pub(crate) fn rows(
        &mut self,
        library: &std::sync::Arc<super::library::Library>,
    ) -> Vec<InspectorRow> {
        // A `Weak` keeps the allocation reserved, so a later library can never
        // be mistaken for this one by reusing the same address.
        let current = std::sync::Arc::downgrade(library);
        if self
            .rows
            .as_ref()
            .is_none_or(|(cached, _)| !cached.ptr_eq(&current))
        {
            self.rows = Some((current, inspector_rows(&library.games)));
        }
        self.rows
            .as_ref()
            .map(|(_, rows)| rows.clone())
            .unwrap_or_default()
    }
}

pub(crate) fn archive_format(kind: &str) -> Option<ArchiveFormat> {
    match kind.to_ascii_lowercase().as_str() {
        "zip" => Some(ArchiveFormat::Zip),
        "sevenzip" | "7z" => Some(ArchiveFormat::SevenZip),
        "rar" => Some(ArchiveFormat::Rar),
        _ => None,
    }
}

pub(crate) fn is_supported_archive(kind: &str) -> bool {
    archive_format(kind).is_some()
}

impl ArchiveInspectorTarget {
    pub(crate) fn from_game(game_id: i64, game: &super::library::Game) -> Option<Self> {
        archive_format(&game.archive.archive_kind)?;
        Some(Self {
            game_id: Some(game_id),
            title: game.title.clone(),
            path: game.archive.absolute_path.clone(),
            media: super::library::media_kind_label(&game.archive.archive_kind).to_string(),
            platform: game.platform.clone(),
            stored_size: game.archive.size_bytes,
        })
    }
}

impl ArchiveInspectorPageState {
    fn current_target(&self) -> Option<&ArchiveInspectorTarget> {
        match &self.status {
            Status::Idle => None,
            Status::Loading { target, .. }
            | Status::LoadingRemote { target, .. }
            | Status::AskRemote { target, .. }
            | Status::Ready { target, .. }
            | Status::Error { target, .. } => Some(target),
        }
    }

    pub(crate) fn set_target(
        &mut self,
        target: Option<ArchiveInspectorTarget>,
        ctx: &egui::Context,
    ) {
        if self.current_target() == target.as_ref() {
            self.poll(ctx);
            if let Status::Ready {
                target, checked_at, ..
            } = &self.status
                && !matches!(&self.status, Status::Ready { inspection, .. } if inspection.remote_read)
            {
                let elapsed = checked_at.elapsed();
                if elapsed >= Duration::from_secs(5) {
                    self.start(target.clone(), ctx);
                } else {
                    ctx.request_repaint_after(Duration::from_secs(5) - elapsed);
                }
            }
            return;
        }
        let Some(target) = target else {
            self.status = Status::Idle;
            return;
        };
        self.start(target, ctx);
    }

    /// Try again after a failure. Starts a fresh inspection even though the
    /// target path is unchanged; a no-op unless currently in the Error state.
    pub(crate) fn retry(&mut self, ctx: &egui::Context) {
        if let Status::Error { target, .. } = &self.status {
            let target = target.clone();
            self.start(target, ctx);
        }
    }

    fn start(&mut self, target: ArchiveInspectorTarget, ctx: &egui::Context) {
        let worker_target = target.clone();
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let result = inspect_path(&worker_target.path, None, &AtomicBool::new(false)).map(
                |mut inspection| {
                    if inspection.format == ArchiveFormat::Zip && inspection.physical_zip_listing {
                        inspection.dat_markers = dat_markers(&worker_target, &inspection.report);
                    }
                    inspection
                },
            );
            let _ = sender.send(result);
            repaint.request_repaint();
        });
        self.status = Status::Loading { target, receiver };
    }

    /// The person agreed to read this one game from remote storage. Runs on a
    /// worker, can be cancelled, and is never repeated on its own.
    fn start_remote(
        &mut self,
        target: ArchiveInspectorTarget,
        mount: PathBuf,
        ctx: &egui::Context,
    ) {
        let path = target.path.clone();
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let result = inspect_path(&path, Some(&mount), &worker_cancel).map(|mut inspection| {
                inspection.remote_read = true;
                inspection
            });
            let _ = sender.send(result);
            repaint.request_repaint();
        });
        self.status = Status::LoadingRemote {
            target,
            receiver,
            cancel,
        };
    }

    /// Stops a remote read the person started. Nothing was changed.
    fn cancel_remote(&mut self) {
        if let Status::LoadingRemote { target, cancel, .. } = &self.status {
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            let target = target.clone();
            self.status = Status::Error {
                target,
                failure: Failure::from(
                    "The inspection was cancelled. Nothing was changed.".to_string(),
                ),
            };
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let result = match &self.status {
            Status::Loading { receiver, .. } | Status::LoadingRemote { receiver, .. } => {
                match receiver.try_recv() {
                    Ok(result) => Some(result),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => Some(Err(Failure::from(
                        "The archive inspection worker stopped unexpectedly.".to_string(),
                    ))),
                }
            }
            _ => None,
        };
        let Some(result) = result else {
            return;
        };
        let target = match &self.status {
            Status::Loading { target, .. } | Status::LoadingRemote { target, .. } => target.clone(),
            _ => return,
        };
        self.status = match result {
            Ok(inspection) => Status::Ready {
                target,
                inspection,
                checked_at: Instant::now(),
            },
            Err(failure) => match failure.remote.clone() {
                Some(mount) => Status::AskRemote {
                    target,
                    mount,
                    failure,
                },
                None => Status::Error { target, failure },
            },
        };
        ctx.request_repaint();
    }
}

/// `remote_mount` is set only when the person agreed to read this one game
/// from that remote mount.
fn inspect_path(
    path: &Path,
    remote_mount: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<ArchiveInspection, Failure> {
    let trusted = match remote_mount {
        Some(mount) => {
            archivefs_core::scan_links::library_link_roots(path).with_remote_mounts_allowed([mount])
        }
        None => archivefs_core::scan_links::library_link_roots(path),
    };
    // A library link is judged before anything is opened, for every format:
    // into unchecked remote storage it is named and offered, never read.
    if let Some(failure) = library_link_failure(path, &trusted, remote_mount.is_some()) {
        return Err(failure);
    }
    let format = archive_format(
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default(),
    )
    .ok_or_else(|| {
        Failure::from("This file is not a supported ZIP, 7z or RAR archive.".to_string())
    })?;
    match format {
        ArchiveFormat::Zip => match inspect_zip_physical(path) {
            Ok(report) => {
                let mut result = inspection(format, report);
                result.physical_zip_listing = true;
                Ok(result)
            }
            // Keep the prior metadata listing available for archives outside
            // the physical preflight bounds; it cannot carry a DAT marker.
            Err(physical) => inspect_archive(path)
                .map(|report| inspection(format, report))
                .map_err(|error| {
                    if physical.message == DAMAGED_ZIP {
                        physical
                    } else {
                        Failure::unreadable(error.to_string())
                    }
                }),
        },
        ArchiveFormat::SevenZip => inspect_sevenz(path, format, &trusted, cancel),
        ArchiveFormat::Rar => inspect_rar(path, format),
        ArchiveFormat::Tar => unreachable!("TAR is not exposed by archive_format"),
    }
}

fn inspection(format: ArchiveFormat, report: InspectorReport) -> ArchiveInspection {
    let listed_logical_size = report
        .entries
        .iter()
        .map(|entry| entry.uncompressed_size)
        .try_fold(0_u64, |total, size| total.checked_add(size));
    ArchiveInspection {
        report,
        format,
        listed_logical_size,
        dat_markers: Vec::new(),
        physical_zip_listing: false,
        remote_read: false,
    }
}

const DAMAGED_ZIP: &str = "This ZIP is damaged or incomplete. EmuWiz changed nothing. Replace it with a complete copy to play the game.";

fn inspect_zip_physical(path: &Path) -> Result<InspectorReport, Failure> {
    let mut file =
        std::fs::File::open(path).map_err(|error| Failure::unreadable(error.to_string()))?;
    let size = file
        .metadata()
        .map_err(|error| Failure::unreadable(error.to_string()))?
        .len();
    let limits = ArchiveLimits {
        max_members: archivefs_core::INSPECTOR_ENTRY_LIMIT,
        ..ArchiveLimits::default()
    };
    let physical =
        preflight_zip(&mut file, size, &limits, &AtomicBool::new(false)).map_err(|error| {
            let technical = format!("physical ZIP listing refused: {error:?}");
            match error {
                // A failed read also arrives here: damaged only when the whole
                // file can still be read.
                ZipPreflightError::Corrupt(_) if reads_to_its_end(&mut file, size) => Failure {
                    message: DAMAGED_ZIP.into(),
                    technical,
                    remote: None,
                },
                _ => Failure::unreadable(technical),
            }
        })?;
    if physical
        .entries
        .iter()
        .any(|entry| entry.flags & ((1 << 0) | (1 << 6) | (1 << 13)) != 0)
    {
        return Err(Failure::unreadable("encrypted ZIP member".into()));
    }
    // Preflight retains every physical central-directory entry, including
    // duplicate names. Use the same byte escaping as DAT member provenance.
    let entries = physical
        .entries
        .iter()
        .take(archivefs_core::INSPECTOR_ENTRY_LIMIT)
        .map(|entry| {
            let name: String = entry
                .name_raw
                .iter()
                .flat_map(|byte| byte.escape_ascii())
                .map(char::from)
                .collect();
            let directory = entry.is_directory;
            InspectorEntry {
                classification: archivefs_core::classify_entry(&name, directory),
                name,
                kind: if directory {
                    InspectorEntryKind::Directory
                } else {
                    InspectorEntryKind::File
                },
                uncompressed_size: entry.logical_size,
                compressed_size: Some(entry.compressed_size),
                compression_method: Some(entry.method.to_string()),
            }
        })
        .collect();
    Ok(InspectorReport {
        entries,
        truncated: physical.entry_count > archivefs_core::INSPECTOR_ENTRY_LIMIT,
        total_entries_in_archive: physical.entry_count,
    })
}

/// Saved member hashes are the only source of a marker. ZIP names and sizes
/// merely locate the physical row that the completed audit identified.
fn dat_markers(
    target: &ArchiveInspectorTarget,
    report: &InspectorReport,
) -> Vec<Option<DatMarker>> {
    let mut markers = vec![None; report.entries.len()];
    let mut conflicts = std::collections::HashSet::new();
    let Some(id) = target.game_id else {
        return markers;
    };
    let Ok(path) = archivefs_core::default_database_path() else {
        return markers;
    };
    let Ok(database) = archivefs_core::Database::open_read_only(&path) else {
        return markers;
    };
    let Ok(identities) = database.library_dat_identities_for_item(id) else {
        return markers;
    };
    let catalogues = archivefs_core::dat::sources::default_dat_sources_config_path()
        .map(|path| archivefs_core::dat::configured_catalogues::load_configured_catalogues(&path))
        .unwrap_or_default();
    for saved in identities {
        let Some((index, marker)) =
            marker_for_identity(&database, id, target, report, &saved, &catalogues)
        else {
            continue;
        };
        // Competing source claims are not collapsed into an arbitrary winner.
        if conflicts.contains(&index) {
            continue;
        }
        if markers[index].is_none() {
            markers[index] = Some(marker);
        } else {
            markers[index] = None;
            conflicts.insert(index);
        }
    }
    markers
}

fn marker_for_identity(
    database: &archivefs_core::Database,
    id: i64,
    target: &ArchiveInspectorTarget,
    report: &InspectorReport,
    saved: &PersistedLibraryDatIdentity,
    catalogues: &std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
) -> Option<(usize, DatMarker)> {
    let member = saved.archive_member.as_ref()?;
    let index = matching_zip_member(report, member)?;
    if !proof_matches_target(saved.audit_file.as_ref(), &target.path)
        || saved.file_state_for_path(&target.path) != DiscFileState::Unchanged
        || !matches!(
            saved.verification_state,
            DatVerificationState::VerifiedSingleMatch { .. }
        )
    {
        return None;
    }
    let algorithm = saved.hash_evidence.matched_algorithm.as_ref()?;
    let hash = saved.hash_evidence.matched_value.as_ref()?;
    if algorithm != &member.algorithm || hash.is_empty() {
        return None;
    }
    let source = catalogues.get(&saved.source.source_id);
    let mut summary = database
        .library_dat_identity_summary_for_item(
            id,
            &saved.source.source_id,
            None,
            source.and_then(|s| s.revision.as_deref()),
            source.is_some(),
        )
        .ok()??;
    if let Some(source) = source {
        source.check_saved_identity(&mut summary);
    }
    let current = current_exact(
        summary.provenance_freshness,
        saved.completeness,
        &saved.verification_state,
        source.is_some(),
    );
    Some((
        index,
        DatMarker {
            current,
            source: saved.source.source_name.clone(),
            algorithm: algorithm.clone(),
            hash: hash.clone(),
        },
    ))
}

fn matching_zip_member(
    report: &InspectorReport,
    member: &archivefs_core::dat::library_identity_summary::ArchiveMemberProvenance,
) -> Option<usize> {
    let entry = report.entries.get(member.member_index)?;
    (member.archive_format == "zip"
        && entry.kind == InspectorEntryKind::File
        && entry.name == member.member_name)
        .then_some(member.member_index)
}

fn proof_matches_target(
    proof: Option<&archivefs_core::identity_source::hashing::FileFingerprint>,
    path: &Path,
) -> bool {
    proof.is_some_and(|proof| {
        proof.path == path && DiscFileState::of(proof) == DiscFileState::Unchanged
    })
}

fn current_exact(
    freshness: DatProvenanceFreshness,
    completeness: DatAuditCompleteness,
    verification: &DatVerificationState,
    source_available: bool,
) -> bool {
    source_available
        && freshness == DatProvenanceFreshness::Current
        && completeness == DatAuditCompleteness::Exhaustive
        && matches!(
            verification,
            DatVerificationState::VerifiedSingleMatch { .. }
        )
}

/// What a library link says before anything is read: a link into remote
/// storage that has not been agreed to is named as that (reading it would mean
/// downloading it) and offered, never reported as unsupported, refused or
/// damaged. Opens no game file. Runs on the worker only.
fn library_link_failure(
    path: &Path,
    trusted: &archivefs_core::safe_read::TrustedRoots,
    agreed: bool,
) -> Option<Failure> {
    use archivefs_core::scan_links::BrokenLinkCause;
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return None;
    }
    let cause = archivefs_core::safe_read::library_link_cause(path, trusted)?;
    let (message, remote) = match &cause {
        BrokenLinkCause::NotChecked { mount } if !agreed => (
            format!(
                "This game is a link to remote storage ({}). Reading it means downloading it, so EmuWiz does not do that on its own. Nothing was read.",
                mount.display()
            ),
            Some(mount.clone()),
        ),
        BrokenLinkCause::StorageUnavailable { .. } => (
            format!(
                "The storage this game is linked to is not answering: {}. This is not a damaged or missing file; try again when the storage is back.",
                cause.label()
            ),
            None,
        ),
        BrokenLinkCause::TargetMissing => (
            "This game is a link, and what it points at is not there any more.".into(),
            None,
        ),
        _ => (
            format!(
                "This game is a link EmuWiz could not follow: {}.",
                cause.label()
            ),
            None,
        ),
    };
    Some(Failure {
        message,
        technical: format!("library link not followed: {}", cause.label()),
        remote,
    })
}

fn inspect_sevenz(
    path: &Path,
    format: ArchiveFormat,
    trusted: &archivefs_core::safe_read::TrustedRoots,
    cancel: &AtomicBool,
) -> Result<ArchiveInspection, Failure> {
    let source = SevenZArchiveSource::open(path, trusted, ArchiveLimits::default(), cancel)
        .map_err(|error| sevenz_failure(&error))?;
    let members: Vec<_> = source.member_metadata().collect();
    let total = members.len();
    let entries = members
        .into_iter()
        .take(MEMBER_LIMIT)
        .map(|(name, size)| InspectorEntry {
            name: name.to_string(),
            kind: if name.ends_with('/') {
                InspectorEntryKind::Directory
            } else {
                InspectorEntryKind::File
            },
            uncompressed_size: size,
            compressed_size: None,
            compression_method: None,
            classification: archivefs_core::classify_entry(name, name.ends_with('/')),
        })
        .collect();
    let report = InspectorReport {
        entries,
        truncated: total > MEMBER_LIMIT,
        total_entries_in_archive: total,
    };
    Ok(inspection(format, report))
}

fn inspect_rar(path: &Path, format: ArchiveFormat) -> Result<ArchiveInspection, Failure> {
    let provider = RarProvider::discover(RAR_TIMEOUT).map_err(|error| rar_failure(&error))?;
    let session = provider
        .open(path, RAR_TIMEOUT)
        .map_err(|error| rar_failure(&error))?;
    let total = session.members.len();
    let entries = session
        .members
        .iter()
        .take(MEMBER_LIMIT)
        .map(|member| InspectorEntry {
            name: member.path.clone(),
            kind: InspectorEntryKind::File,
            uncompressed_size: member.size,
            compressed_size: member.packed_size,
            compression_method: Some(member.method.clone()),
            classification: archivefs_core::classify_entry(&member.path, false),
        })
        .collect();
    let report = InspectorReport {
        entries,
        truncated: total > MEMBER_LIMIT,
        total_entries_in_archive: total,
    };
    Ok(inspection(format, report))
}

fn format_size(size: Option<u64>) -> String {
    let Some(size) = size else {
        return "unknown".into();
    };
    if size < 1024 {
        return format!("{size} B");
    }
    if size < 1024 * 1024 {
        return format!("{:.1} KiB", size as f64 / 1024.0);
    }
    if size < 1024 * 1024 * 1024 {
        return format!("{:.1} MiB", size as f64 / (1024.0 * 1024.0));
    }
    format!("{:.2} GiB", size as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn show_entry(ui: &mut egui::Ui, entry: &InspectorEntry, marker: Option<&DatMarker>) {
    ui.horizontal_wrapped(|ui| {
        ui.label(&entry.name);
        ui.weak(format!(
            "{} · {}",
            entry.classification.label(),
            format_size(Some(entry.uncompressed_size))
        ));
        if let Some(marker) = marker {
            ui.strong(if marker.current {
                "Current exact DAT match"
            } else {
                "Historical DAT match"
            })
            .on_hover_text(format!(
                "{}: {} {}. Recorded from {}.",
                bounded_evidence_text(&marker.source),
                bounded_evidence_text(&marker.algorithm),
                bounded_evidence_text(&marker.hash),
                if marker.current {
                    "a current verified audit"
                } else {
                    "an earlier audit; recheck to establish current identity"
                }
            ));
        }
    });
}

fn bounded_evidence_text(value: &str) -> String {
    super::identity_review::provenance_text(&value.chars().take(128).collect::<String>())
}

pub(crate) fn show(
    ui: &mut egui::Ui,
    state: &mut ArchiveInspectorPageState,
    target: Option<ArchiveInspectorTarget>,
) {
    state.set_target(target, ui.ctx());
    ui.heading("Archive Inspector");
    ui.label("Read-only archive evidence. EmuWiz lists metadata without extracting or changing anything.");

    if !matches!(&state.status, Status::Idle) {
        // The target is shown below from the active status; all non-idle
        // states carry the same immutable target for this inspection.
        if let Some(target) = state.current_target() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong(&target.title);
                ui.label(format!("{} · {}", target.media, target.path.display()));
                ui.label(format!("Platform: {}", target.platform));
            });
        }
        ui.add_space(8.0);
        let mut retry = false;
        let mut agree: Option<PathBuf> = None;
        let mut cancel = false;
        match &state.status {
            Status::LoadingRemote { .. } => {
                ui.spinner();
                ui.label("Reading this game from remote storage, as you asked…");
                ui.small("Only this one game is read, in the background. Cancel stops it; nothing is changed.");
                cancel = ui.button("Cancel").clicked();
            }
            Status::AskRemote {
                target,
                mount,
                failure,
            } => {
                ui.label(&failure.message);
                let size = match target.stored_size {
                    Some(bytes) => format!("It is about {}.", format_size(Some(bytes))),
                    None => "Its size is not known.".to_string(),
                };
                ui.label(format!(
                    "Inspect anyway? {size} Only this game is read, once, in the background, and you can cancel."
                ));
                if ui.button("Inspect anyway").clicked() {
                    agree = Some(mount.clone());
                }
            }
            Status::Loading { .. } => {
                ui.spinner();
                ui.label("Inspecting archive metadata in the background…");
            }
            Status::Error { failure, .. } => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    "Archive inspection unavailable",
                );
                ui.label(&failure.message);
                ui.small("Nothing was changed: this page only reads archive metadata.");
                ui.label("Check the source file or its drive before trying again.");
                retry = ui.button("Try again").clicked();
                ui.collapsing("Technical details", |ui| ui.monospace(&failure.technical));
            }
            Status::Ready { inspection, .. } => show_report(ui, inspection),
            Status::Idle => unreachable!(),
        }
        if retry {
            state.retry(ui.ctx());
        }
        if cancel {
            state.cancel_remote();
        }
        if let Some(mount) = agree
            && let Some(target) = state.current_target().cloned()
        {
            state.start_remote(target, mount, ui.ctx());
        }
        return;
    }
    ui.label(
        "Choose an archive-backed game from Games or Advanced media tools to inspect its contents.",
    );
}

fn show_report(ui: &mut egui::Ui, inspection: &ArchiveInspection) {
    let report = &inspection.report;
    ui.label("Listing succeeded. Names and sizes do not prove that the contents are complete or undamaged; use Check Games for verification.");
    if inspection.format == ArchiveFormat::Zip && !inspection.physical_zip_listing {
        ui.colored_label(ui.visuals().warn_fg_color,
            "Physical ZIP positions could not be established. Duplicate names may be collapsed; DAT member markers are withheld.");
    }
    let likely = report
        .entries
        .iter()
        .filter(|entry| entry.classification == InspectorEntryClassification::LikelyContent)
        .count();
    let nested = report
        .entries
        .iter()
        .filter(|entry| entry.classification == InspectorEntryClassification::NestedArchive)
        .count();
    ui.horizontal_wrapped(|ui| {
        ui.strong(inspection.format.label());
        ui.label(format!("{} entries", report.total_entries_in_archive));
        ui.label(format!("{likely} likely game/media files"));
        ui.label(format!(
            "{} total listed",
            format_size(inspection.listed_logical_size)
        ));
    });
    if report.truncated {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!(
                "Only the first {} entries are shown; the listing is bounded.",
                report.entries.len()
            ),
        );
    }
    if nested > 0 {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!("{nested} nested archive(s) found. EmuWiz will not open them automatically."),
        );
    }
    let likely_entries: Vec<_> = report
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.classification == InspectorEntryClassification::LikelyContent)
        .collect();
    ui.collapsing(
        format!("Likely game/media files ({})", likely_entries.len()),
        |ui| {
            if likely_entries.is_empty() {
                ui.label("No likely game or media files were recognised by their member names.");
            } else {
                for (index, entry) in likely_entries {
                    show_entry(
                        ui,
                        entry,
                        inspection.dat_markers.get(index).and_then(Option::as_ref),
                    );
                }
            }
        },
    );
    ui.collapsing(format!("All members ({})", report.entries.len()), |ui| {
        egui::ScrollArea::vertical()
            .max_height(280.0)
            .min_scrolled_height(280.0)
            .show(ui, |ui| {
                for (index, entry) in report.entries.iter().enumerate() {
                    show_entry(
                        ui,
                        entry,
                        inspection.dat_markers.get(index).and_then(Option::as_ref),
                    );
                }
            });
    });
    ui.collapsing("Technical details", |ui| {
        ui.label("Member names and declared sizes only; no member data was extracted.");
        ui.label("Platform identity comes from the selected catalogue record, not archive filenames alone.");
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::dat::library_identity_summary::ArchiveMemberProvenance;

    #[test]
    fn a_cut_off_zip_is_damaged_and_an_unreachable_one_is_not() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("Game.zip");
        std::fs::write(&path, [b"PK\x03\x04".as_slice(), &[1; 4096]].concat()).unwrap();
        let cut = inspect_zip_physical(&path).unwrap_err();
        assert_eq!(cut.message, DAMAGED_ZIP);
        let gone = inspect_zip_physical(&temp.path().join("Gone.zip")).unwrap_err();
        assert!(
            gone.message.contains("drive is connected"),
            "{}",
            gone.message
        );
    }

    fn zip_report(names: &[&str], shown: usize) -> InspectorReport {
        InspectorReport {
            entries: names
                .iter()
                .take(shown)
                .map(|name| InspectorEntry {
                    name: (*name).into(),
                    kind: InspectorEntryKind::File,
                    uncompressed_size: 1,
                    compressed_size: Some(1),
                    compression_method: None,
                    classification: InspectorEntryClassification::LikelyContent,
                })
                .collect(),
            truncated: shown < names.len(),
            total_entries_in_archive: names.len(),
        }
    }

    fn member(index: usize, name: &str) -> ArchiveMemberProvenance {
        ArchiveMemberProvenance {
            member_name: name.into(),
            member_index: index,
            archive_format: "zip".into(),
            algorithm: "SHA-1".into(),
            cue_sheet_differs: false,
        }
    }

    #[test]
    fn duplicate_names_require_the_saved_physical_index_and_name() {
        let report = zip_report(&["game.rom", "game.rom"], 2);
        assert_eq!(
            matching_zip_member(&report, &member(1, "game.rom")),
            Some(1)
        );
        assert_eq!(
            matching_zip_member(&report, &member(0, "game.rom")),
            Some(0)
        );
        assert_eq!(matching_zip_member(&report, &member(1, "other.rom")), None);
    }

    #[test]
    fn physical_zip_listing_retains_duplicate_name_positions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("duplicates.zip");
        std::fs::write(&path, include_bytes!("test_fixtures/duplicate_names.zip")).unwrap();
        let report = inspect_zip_physical(&path).unwrap();
        assert_eq!(report.entries.len(), 2);
        assert_eq!(
            matching_zip_member(&report, &member(1, "game.rom")),
            Some(1)
        );
    }

    #[test]
    fn missing_truncated_and_changed_members_have_no_marker_location() {
        let report = zip_report(&["first.rom", "second.rom"], 1);
        assert_eq!(matching_zip_member(&report, &member(1, "second.rom")), None);
        assert_eq!(
            matching_zip_member(
                &zip_report(&["first.rom", "changed.rom"], 2),
                &member(1, "second.rom")
            ),
            None
        );
        assert_eq!(
            matching_zip_member(&report, &member(2, "missing.rom")),
            None
        );
    }

    #[test]
    fn changed_or_missing_archive_cannot_reuse_saved_member_proof() {
        use archivefs_core::identity_source::hashing::FileFingerprint;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.zip");
        std::fs::write(&path, b"original").unwrap();
        let proof = FileFingerprint::observe(&path).unwrap();
        assert!(proof_matches_target(Some(&proof), &path));
        assert!(!proof_matches_target(
            Some(&proof),
            &dir.path().join("other.zip")
        ));
        std::fs::write(&path, b"changed contents").unwrap();
        assert!(!proof_matches_target(Some(&proof), &path));
        std::fs::remove_file(&path).unwrap();
        assert!(!proof_matches_target(Some(&proof), &path));
    }

    #[test]
    fn current_exact_requires_fresh_complete_verified_source_evidence() {
        let exact = DatVerificationState::VerifiedSingleMatch {
            algorithm: "SHA-1".into(),
        };
        assert!(current_exact(
            DatProvenanceFreshness::Current,
            DatAuditCompleteness::Exhaustive,
            &exact,
            true
        ));
        assert!(!current_exact(
            DatProvenanceFreshness::Stale,
            DatAuditCompleteness::Exhaustive,
            &exact,
            true
        ));
        assert!(!current_exact(
            DatProvenanceFreshness::Unknown,
            DatAuditCompleteness::Exhaustive,
            &exact,
            true
        ));
        assert!(!current_exact(
            DatProvenanceFreshness::Current,
            DatAuditCompleteness::Partial,
            &exact,
            true
        ));
        assert!(!current_exact(
            DatProvenanceFreshness::Current,
            DatAuditCompleteness::Exhaustive,
            &exact,
            false
        ));
        assert!(!current_exact(
            DatProvenanceFreshness::Current,
            DatAuditCompleteness::Exhaustive,
            &DatVerificationState::Probable,
            true
        ));
    }

    #[test]
    fn selection_change_discards_the_prior_archive_and_marker() {
        let ctx = egui::Context::default();
        let (sender, receiver) = mpsc::channel();
        let old = ArchiveInspectorTarget {
            game_id: Some(1),
            title: "old".into(),
            path: "/old.zip".into(),
            media: "ZIP".into(),
            platform: "test".into(),
            stored_size: None,
        };
        let mut state = ArchiveInspectorPageState {
            status: Status::Loading {
                target: old.clone(),
                receiver,
            },
            rows: None,
        };
        let mut new = old;
        new.game_id = Some(2);
        new.path = "/new.zip".into();
        state.set_target(Some(new.clone()), &ctx);
        assert_eq!(state.current_target(), Some(&new));
        assert!(sender.send(Err(Failure::from("late".to_string()))).is_err());
    }

    #[test]
    fn ready_evidence_refreshes_in_the_background() {
        let ctx = egui::Context::default();
        let target = target();
        let mut state = ArchiveInspectorPageState {
            status: Status::Ready {
                target: target.clone(),
                inspection: inspection(ArchiveFormat::Zip, zip_report(&["game.rom"], 1)),
                checked_at: Instant::now() - Duration::from_secs(6),
            },
            rows: None,
        };
        state.set_target(Some(target), &ctx);
        assert!(matches!(state.status, Status::Loading { .. }));
    }

    #[test]
    fn clearing_selection_discards_old_worker_results() {
        let ctx = egui::Context::default();
        let (sender, receiver) = mpsc::channel();
        let mut state = ArchiveInspectorPageState::default();
        state.status = Status::Loading {
            target: ArchiveInspectorTarget {
                game_id: Some(1),
                title: "QA".into(),
                path: "/synthetic.zip".into(),
                media: "zip".into(),
                platform: "QA".into(),
                stored_size: None,
            },
            receiver,
        };
        state.set_target(None, &ctx);
        assert!(
            sender
                .send(Err(Failure::from("late result".to_string())))
                .is_err()
        );
        state.poll(&ctx);
        assert!(matches!(state.status, Status::Idle));
    }

    #[test]
    fn error_details_are_closed_and_retry_visible_at_both_window_sizes() {
        fn text(shape: &egui::Shape, out: &mut String) {
            match shape {
                egui::Shape::Text(t) => out.push_str(t.galley.text()),
                egui::Shape::Vec(v) => {
                    for s in v {
                        text(s, out);
                    }
                }
                _ => {}
            }
        }
        for size in [[1280.0, 800.0], [700.0, 520.0]] {
            let ctx = egui::Context::default();
            let target = ArchiveInspectorTarget {
                game_id: Some(1),
                title: "QA archive".into(),
                path: "/synthetic.zip".into(),
                media: "zip".into(),
                platform: "QA".into(),
                stored_size: None,
            };
            let mut state = ArchiveInspectorPageState::default();
            state.status = Status::Error {
                target: target.clone(),
                failure: Failure {
                    message: "Could not inspect the archive".into(),
                    technical: "PRIVATE_RAW_ERROR".into(),
                    remote: None,
                },
            };
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .show(ctx, |ui| show(ui, &mut state, Some(target.clone())));
                },
            );
            let mut rendered = String::new();
            for s in output.shapes {
                text(&s.shape, &mut rendered);
            }
            assert!(rendered.contains("Try again"));
            assert!(
                rendered.contains("Nothing was changed: this page only reads archive metadata.")
            );
            assert!(!rendered.contains("PRIVATE_RAW_ERROR"));
        }
    }

    #[test]
    fn supported_archive_formats_are_explicit() {
        assert_eq!(archive_format("zip"), Some(ArchiveFormat::Zip));
        assert_eq!(archive_format("7z"), Some(ArchiveFormat::SevenZip));
        assert_eq!(archive_format("sevenzip"), Some(ArchiveFormat::SevenZip));
        assert_eq!(archive_format("rar"), Some(ArchiveFormat::Rar));
        assert_eq!(archive_format("tar"), None);
    }

    #[test]
    fn classifications_surface_nested_and_likely_content_without_opening_members() {
        assert_eq!(
            archivefs_core::classify_entry("disc/game.iso", false),
            InspectorEntryClassification::LikelyContent
        );
        assert_eq!(
            archivefs_core::classify_entry("payload.zip", false),
            InspectorEntryClassification::NestedArchive
        );
    }

    #[test]
    fn bounded_report_is_truthful() {
        let report = InspectorReport {
            entries: vec![],
            truncated: true,
            total_entries_in_archive: MEMBER_LIMIT + 1,
        };
        assert!(report.truncated);
        assert!(report.total_entries_in_archive > report.entries.len());
    }

    #[test]
    fn zip_sevenzip_and_rar_reports_share_the_same_read_only_projection() {
        for format in [
            ArchiveFormat::Zip,
            ArchiveFormat::SevenZip,
            ArchiveFormat::Rar,
        ] {
            let report = InspectorReport {
                entries: vec![InspectorEntry {
                    name: "game.iso".into(),
                    kind: InspectorEntryKind::File,
                    uncompressed_size: 42,
                    compressed_size: Some(21),
                    compression_method: None,
                    classification: InspectorEntryClassification::LikelyContent,
                }],
                truncated: false,
                total_entries_in_archive: 1,
            };
            let view = inspection(format, report);
            assert_eq!(view.format, format);
            assert_eq!(view.listed_logical_size, Some(42));
            assert_eq!(view.report.entries.len(), 1);
        }
    }

    fn target() -> ArchiveInspectorTarget {
        ArchiveInspectorTarget {
            game_id: None,
            title: "Broken".into(),
            path: PathBuf::from("/nonexistent/broken.7z"),
            media: "Disc".into(),
            platform: "PS1".into(),
            stored_size: None,
        }
    }

    #[test]
    fn a_library_link_is_named_as_a_link_and_never_as_unsupported_or_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let real = elsewhere.path().join("game.7z");
        std::fs::write(&real, b"x").unwrap();
        let good = dir.path().join("good.7z");
        let broken = dir.path().join("broken.7z");
        let plain = dir.path().join("plain.7z");
        std::os::unix::fs::symlink(&real, &good).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("gone.7z"), &broken).unwrap();
        std::fs::write(&plain, b"x").unwrap();
        let roots = |path: &Path| archivefs_core::scan_links::library_link_roots(path);
        // A link to a local file elsewhere is followed by the library policy.
        assert!(library_link_failure(&good, &roots(&good), false).is_none());
        // A file that is not a link is not this check's business.
        assert!(library_link_failure(&plain, &roots(&plain), false).is_none());
        let failure =
            library_link_failure(&broken, &roots(&broken), false).expect("a broken link is named");
        assert!(failure.remote.is_none());
        assert!(failure.message.contains("link"), "{}", failure.message);
        assert!(!failure.message.contains("unsupported") && !failure.message.contains("damaged"));
    }

    #[test]
    fn a_link_to_remote_storage_asks_first_and_a_remote_read_is_never_refreshed_or_unstoppable() {
        let ctx = egui::Context::default();
        let mut target = target();
        target.stored_size = Some(867_720_079);
        // A refusal that names a remote mount becomes a question, not an error.
        let (sender, receiver) = mpsc::channel();
        let mut state = ArchiveInspectorPageState {
            status: Status::Loading {
                target: target.clone(),
                receiver,
            },
            rows: None,
        };
        sender
            .send(Err(Failure {
                message: "link".into(),
                technical: "t".into(),
                remote: Some(PathBuf::from("/mnt/remote")),
            }))
            .unwrap();
        state.poll(&ctx);
        assert!(
            matches!(&state.status, Status::AskRemote { mount, .. } if mount == Path::new("/mnt/remote"))
        );
        assert!(format_size(target.stored_size).contains("MiB"));
        assert_eq!(format_size(Some(3 << 30)), "3.00 GiB");
        // Cancelling a remote read stops it and says nothing was changed.
        let (_sender, receiver) = mpsc::channel();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        state.status = Status::LoadingRemote {
            target: target.clone(),
            receiver,
            cancel: cancel.clone(),
        };
        state.cancel_remote();
        assert!(cancel.load(std::sync::atomic::Ordering::SeqCst));
        assert!(
            matches!(&state.status, Status::Error { failure, .. } if failure.message.contains("Nothing was changed"))
        );
        // A finished remote read is not read again after five seconds.
        let mut done = inspection(ArchiveFormat::Zip, zip_report(&["game.rom"], 1));
        done.remote_read = true;
        state.status = Status::Ready {
            target: target.clone(),
            inspection: done,
            checked_at: Instant::now() - Duration::from_secs(60),
        };
        state.set_target(Some(target), &ctx);
        assert!(matches!(state.status, Status::Ready { .. }));
    }

    #[test]
    fn sevenz_failure_is_plain_language_not_debug() {
        let error = ArchiveMemberSourceError::Corrupt {
            detail: "bad header".into(),
        };
        let failure = sevenz_failure(&error);
        assert_ne!(failure.message, format!("{error:?}"));
        assert!(!failure.message.contains("Corrupt {"));
        assert!(failure.technical.contains("Corrupt"));
    }

    #[test]
    fn rar_failure_is_plain_language_not_debug() {
        let error = RarError::CorruptArchive {
            detail: "bad".into(),
        };
        let failure = rar_failure(&error);
        assert_ne!(failure.message, format!("{error:?}"));
        assert_ne!(failure.message, error.to_string());
        assert!(failure.technical.contains("CorruptArchive"));
    }

    #[test]
    fn retry_restarts_from_error_with_unchanged_target() {
        let ctx = egui::Context::default();
        let mut state = ArchiveInspectorPageState {
            status: Status::Error {
                target: target(),
                failure: Failure::from("boom".to_string()),
            },
            rows: None,
        };
        // Same target again does nothing (documented set_target behaviour)...
        state.set_target(Some(target()), &ctx);
        assert!(matches!(state.status, Status::Error { .. }));
        // ...but Retry starts a fresh inspection.
        state.retry(&ctx);
        assert!(matches!(state.status, Status::Loading { .. }));
    }

    #[test]
    fn retry_without_a_target_is_a_safe_noop() {
        let ctx = egui::Context::default();
        let mut state = ArchiveInspectorPageState::default();
        state.retry(&ctx);
        assert!(matches!(state.status, Status::Idle));
    }

    #[test]
    fn rar_backend_failure_names_the_exit_code_without_raw_debug() {
        let error = RarError::BackendFailure {
            status: Some(2),
            detail: "7zz exited with an error".into(),
        };
        let failure = rar_failure(&error);
        assert_ne!(failure.message, format!("{error:?}"));
        assert!(failure.message.contains("exit code 2"));
        assert!(!failure.message.contains("BackendFailure"));
        assert!(failure.technical.contains("BackendFailure"));
    }

    #[test]
    fn rar_ambiguous_listing_explains_a_safe_refusal_not_a_bug() {
        let error = RarError::AmbiguousListing {
            detail: "duplicate header offsets".into(),
        };
        let failure = rar_failure(&error);
        assert_ne!(failure.message, format!("{error:?}"));
        assert!(failure.message.contains("refused"));
        assert!(!failure.message.contains("AmbiguousListing"));
        assert!(failure.technical.contains("AmbiguousListing"));
    }

    #[test]
    fn rar_duplicate_path_names_the_duplicated_path() {
        let error = RarError::DuplicatePath {
            path: "disc/game.bin".into(),
        };
        let failure = rar_failure(&error);
        assert_ne!(failure.message, format!("{error:?}"));
        assert!(failure.message.contains("disc/game.bin"));
        assert!(!failure.message.contains("DuplicatePath"));
        assert!(failure.technical.contains("DuplicatePath"));
    }

    #[test]
    fn error_state_says_inspection_changed_nothing() {
        let mut state = ArchiveInspectorPageState {
            status: Status::Error {
                target: target(),
                failure: Failure::from("boom".to_string()),
            },
            rows: None,
        };
        let context = egui::Context::default();
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        let output = context.run(raw_input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut state, Some(target())));
        });
        let found = output.shapes.iter().any(|clipped| {
            fn has(shape: &egui::Shape, needle: &str) -> bool {
                match shape {
                    egui::Shape::Text(text) => text.galley.text().contains(needle),
                    egui::Shape::Vec(nested) => nested.iter().any(|s| has(s, needle)),
                    _ => false,
                }
            }
            has(&clipped.shape, "Nothing was changed")
        });
        assert!(found, "the error state must reassure that nothing changed");
    }
}
