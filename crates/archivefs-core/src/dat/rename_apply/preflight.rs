//! Preflight checks: everything that must be re-verified immediately before a
//! rename is executed.
//!
//! Every check below is run twice: once for the whole batch (so a hard
//! conflict stops the batch before it starts), and again immediately before
//! each individual rename (so a hostile change between review and apply, or
//! between preflight and rename, is caught). Any failure means the entry is
//! **not** renamed - the executor marks it Skipped or ApplyFailed and stops
//! rather than continuing blindly.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path};

use crate::safe_read::TrustedRoots;

use super::identity::{capture_identity, identity_matches};
use super::model::{EntryState, TransactionEntry, TransactionOperation};

/// A named reason a preflight check failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreflightFailure {
    SourceMissing,
    SourceNotRegular,
    SourceIsSymlink,
    SourceIdentityChanged,
    SourceBasenameChanged,
    /// The new name is taken by another file.
    DestinationExists {
        name: String,
    },
    /// `existing`, in the same folder, differs from the new name `wanted`
    /// only in capital letters.
    DestinationCaseCollision {
        wanted: String,
        existing: String,
    },
    DestinationUnsafe,
    DestinationParentChanged,
    OutsideTrustedRoot,
    CrossFilesystemUnsupported,
    DestinationOnDifferentFilesystem,
    GenerationMismatch {
        current: u64,
        expected: u64,
    },
    NotApproved,
    NotActionable,
    ConflictingBatchTarget,
}

impl PreflightFailure {
    pub fn reason(&self) -> String {
        match self {
            Self::SourceMissing => "the source file no longer exists".to_string(),
            Self::SourceNotRegular => "the source is no longer a regular file".to_string(),
            Self::SourceIsSymlink => {
                "the source has been replaced by a symlink; a symlink is never renamed".to_string()
            }
            Self::SourceIdentityChanged => {
                "the source file is no longer the same object that was reviewed, or its drive has \
                 another number now. Make a new preview to rename it"
                    .to_string()
            }
            Self::SourceBasenameChanged => {
                "the source file has been renamed since review".to_string()
            }
            Self::DestinationExists { name } => format!(
                "another file named \"{name}\" now exists in this folder, and EmuWiz never \
                 overwrites a file"
            ),
            Self::DestinationCaseCollision { wanted, existing } => format!(
                "this folder already has \"{existing}\", and the new name \"{wanted}\" differs \
                 from it only in capital letters"
            ),
            Self::DestinationUnsafe => {
                "the destination name is no longer a safe filename".to_string()
            }
            Self::DestinationParentChanged => {
                "the destination parent directory is no longer the same directory".to_string()
            }
            Self::OutsideTrustedRoot => {
                "the rename would operate outside the configured trusted roots".to_string()
            }
            Self::CrossFilesystemUnsupported => {
                "the source and destination are not in the same directory".to_string()
            }
            Self::DestinationOnDifferentFilesystem => {
                "the source and destination are on different filesystems; a cross-filesystem \
                 move is not yet supported safely"
                    .to_string()
            }
            Self::GenerationMismatch { current, expected } => format!(
                "the plan generation changed since approval (now {current}, expected {expected}); \
                 the plan is stale"
            ),
            Self::NotApproved => {
                "this proposal has not been explicitly approved by the user".to_string()
            }
            Self::NotActionable => {
                "this proposal is not in a Suggested, actionable state".to_string()
            }
            Self::ConflictingBatchTarget => {
                "two proposals in this batch target the same destination".to_string()
            }
        }
    }
}

/// Whether a [`PreflightFailure::reason`] says that another file has the new
/// name, or one that differs only in capital letters. Also the words older
/// History records hold.
pub fn says_name_is_taken(reason: &str) -> bool {
    [
        "now exists",
        "only in capital letters",
        "only by case",
        "target the same destination",
    ]
    .iter()
    .any(|words| reason.contains(words))
}

/// Where the destination may live relative to the source.
///
/// [`DirectoryPolicy::SameDirectory`] is the rename-apply default: a rename
/// may only stay in the source's own directory. [`DirectoryPolicy::SameFilesystem`]
/// additionally permits a move into a different directory **on the same
/// filesystem** - the master-ROM-root case - and rejects a genuine
/// cross-filesystem move outright.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DirectoryPolicy {
    /// The destination must be in the source's exact directory.
    #[default]
    SameDirectory,
    /// The destination may be elsewhere, but must be on the same filesystem.
    SameFilesystem,
}

/// Options that shape a preflight pass.
#[derive(Debug, Clone)]
pub struct PreflightOptions<'a> {
    /// The plan generation the transaction was built for. Must equal the
    /// caller's current generation.
    pub plan_generation: u64,
    /// The current plan generation.
    pub current_generation: u64,
    /// The set of source paths the user explicitly approved.
    pub approved_paths: &'a BTreeSet<String>,
    /// The configured trusted roots. An empty set refuses everything.
    pub trusted: &'a TrustedRoots,
    /// The destination paths of every entry in the batch (to detect two
    /// entries targeting one destination).
    pub batch_destinations: &'a BTreeSet<String>,
    /// Whether the destination may live outside the source's directory.
    pub directory_policy: DirectoryPolicy,
    /// Whether a symlink object (not its target) is an acceptable source.
    /// Defaults to false: rename-apply only ever renames regular files. The
    /// ROM organiser's symlink-only mode sets this so the *link object itself*
    /// is moved; the target is never dereferenced and the link's identity is
    /// still re-verified.
    pub allow_symlink_source: bool,
}

/// Runs every preflight check for one entry. Returns `Ok(())` when the entry
/// is safe to rename right now, or `Err(failures)` listing every failing
/// check.
pub fn run_preflight(
    entry: &TransactionEntry,
    options: &PreflightOptions<'_>,
) -> Result<(), Vec<PreflightFailure>> {
    let mut failures = Vec::new();

    let link_operation = match &entry.operation {
        TransactionOperation::RenameMove => None,
        TransactionOperation::ReplaceExisting { .. } => {
            if super::replacement::published(entry) != Ok(false) {
                failures.push(PreflightFailure::DestinationUnsafe);
            }
            None
        }
        TransactionOperation::CreateSymlink {
            expected_target,
            destination_root,
        } => {
            if expected_target != &entry.source_path
                || !expected_target.is_absolute()
                || !destination_is_confined(&entry.destination_path, destination_root)
            {
                failures.push(PreflightFailure::OutsideTrustedRoot);
            }
            Some(expected_target)
        }
        TransactionOperation::CreateHardlink {
            expected_source,
            destination_root,
        } => {
            if expected_source != &entry.source_path
                || !expected_source.is_absolute()
                || !destination_is_confined(&entry.destination_path, destination_root)
            {
                failures.push(PreflightFailure::OutsideTrustedRoot);
            }
            Some(expected_source)
        }
        TransactionOperation::CreateCopy {
            expected_source,
            destination_root,
        } => {
            if expected_source != &entry.source_path
                || !expected_source.is_absolute()
                || !destination_is_confined(&entry.destination_path, destination_root)
            {
                failures.push(PreflightFailure::OutsideTrustedRoot);
            }
            Some(expected_source)
        }
    };

    if options.plan_generation != options.current_generation {
        failures.push(PreflightFailure::GenerationMismatch {
            current: options.current_generation,
            expected: options.plan_generation,
        });
    }

    if !options
        .approved_paths
        .contains(&entry.source_path.to_string_lossy().into_owned())
    {
        failures.push(PreflightFailure::NotApproved);
    }

    // The destination basename must still be a single, safe component.
    if !is_safe_basename(&entry.proposed_basename) {
        failures.push(PreflightFailure::DestinationUnsafe);
    }

    // Directory placement is a rename/move-only rule. A symlink retains its
    // source, so a linked library may deliberately cross directories and
    // filesystems; its destination authority is instead the persisted
    // `destination_root` checked above and again at mutation time.
    let source_parent = entry.source_path.parent();
    let destination_parent = entry.destination_path.parent();
    if link_operation.is_none() {
        match options.directory_policy {
            DirectoryPolicy::SameDirectory => {
                if source_parent != destination_parent {
                    failures.push(PreflightFailure::CrossFilesystemUnsupported);
                }
            }
            DirectoryPolicy::SameFilesystem => {
                if !same_filesystem(source_parent, destination_parent) {
                    failures.push(PreflightFailure::DestinationOnDifferentFilesystem);
                }
            }
        }
    }

    // Trusted-root containment. An empty set proves nothing is contained, so
    // it refuses: `TrustedRoots::from_paths` drops unresolvable roots, and an
    // unmounted or misconfigured library must never mean "unrestricted".
    if options.trusted.is_empty() {
        failures.push(PreflightFailure::OutsideTrustedRoot);
    } else {
        let Some(source_parent) = source_parent else {
            failures.push(PreflightFailure::OutsideTrustedRoot);
            return Err(failures);
        };
        let canonical_parent = canonical_folder(source_parent);
        let inside = canonical_parent
            .as_deref()
            .is_some_and(|parent| options.trusted.contains_canonical(parent));
        let destination_parent_ok = link_operation.is_some()
            || destination_parent
                .and_then(canonical_folder)
                .as_deref()
                .is_some_and(|parent| options.trusted.contains_canonical(parent));
        if !inside || !destination_parent_ok {
            failures.push(PreflightFailure::OutsideTrustedRoot);
        }
    }

    // Source object identity.
    match capture_identity(&entry.source_path) {
        Err(_) => failures.push(PreflightFailure::SourceMissing),
        Ok(current) => {
            if current.kind == super::model::ObjectKind::Symlink
                || current.kind == super::model::ObjectKind::BrokenSymlink
            {
                if !options.allow_symlink_source {
                    failures.push(PreflightFailure::SourceIsSymlink);
                }
            } else if current.kind != super::model::ObjectKind::RegularFile {
                failures.push(PreflightFailure::SourceNotRegular);
            }
            if !identity_matches(&entry.identity, &current) {
                failures.push(PreflightFailure::SourceIdentityChanged);
            }
        }
    }

    // Source basename unchanged.
    let source_basename = entry
        .source_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    if source_basename.as_deref() != Some(entry.original_basename.as_str()) {
        failures.push(PreflightFailure::SourceBasenameChanged);
    }

    // Destination must not exist.
    if matches!(
        entry.operation,
        TransactionOperation::ReplaceExisting { .. }
    ) {
        // The exact existing target was checked above; existence alone grants no authority.
    } else if std::fs::symlink_metadata(&entry.destination_path).is_ok() {
        // Only this transaction's persisted creation proof can permit an
        // interrupted or repeated Apply. Link text alone grants no ownership.
        let own_link = matches!(entry.state, EntryState::Applying | EntryState::Applied)
            && matches!(&entry.operation, TransactionOperation::CreateSymlink { expected_target, .. }
                if entry.created_link_identity().is_some_and(|proof|
                    capture_identity(&entry.destination_path).is_ok_and(|actual|
                        super::identity::link_identity_matches(&proof, &actual))
                    && std::fs::read_link(&entry.destination_path).is_ok_and(|target| target == *expected_target)));
        if !own_link {
            failures.push(taken_by(entry));
        }
    } else {
        // Case-only collision re-checked against the live destination
        // directory: a file whose name differs from the destination only by
        // case may have appeared since the plan was built.
        if let Some(parent) = entry.destination_path.parent()
            && folder_ignores_case(parent)
            && let Ok(entries) = std::fs::read_dir(parent)
        {
            let proposed_lower = entry.proposed_basename.to_ascii_lowercase();
            let existing = entries.flatten().find_map(|dir_entry| {
                let name = dir_entry.file_name().to_string_lossy().into_owned();
                (name.to_ascii_lowercase() == proposed_lower
                    && name != entry.original_basename
                    && name != entry.proposed_basename)
                    .then_some(name)
            });
            if let Some(existing) = existing {
                failures.push(PreflightFailure::DestinationCaseCollision {
                    wanted: entry.proposed_basename.clone(),
                    existing,
                });
            }
        }
    }

    // No conflicting batch target.
    if options
        .batch_destinations
        .contains(&entry.destination_path.to_string_lossy().into_owned())
    {
        failures.push(PreflightFailure::ConflictingBatchTarget);
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures)
    }
}

/// Which file is at the new name. A drive that ignores capital letters finds
/// "GAME.bin" when asked for "Game.bin", so the folder's own spelling is named.
fn taken_by(entry: &TransactionEntry) -> PreflightFailure {
    let wanted = entry.proposed_basename.clone();
    let names: Vec<String> = entry
        .destination_path
        .parent()
        .and_then(|parent| std::fs::read_dir(parent).ok())
        .into_iter()
        .flat_map(|names| names.flatten())
        .map(|name| name.file_name().to_string_lossy().into_owned())
        .filter(|name| name.eq_ignore_ascii_case(&wanted))
        .collect();
    match names.into_iter().find(|name| *name != wanted) {
        // Only when that spelling is the one the drive found.
        Some(existing) if same_file(&entry.destination_path, &existing) => {
            PreflightFailure::DestinationCaseCollision { wanted, existing }
        }
        _ => PreflightFailure::DestinationExists { name: wanted },
    }
}

/// Whether `name`, beside `path`, is the very file `path` leads to.
fn same_file(path: &Path, name: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |path: &Path| std::fs::symlink_metadata(path).map(|m| (m.dev(), m.ino()));
    matches!((id(path), id(&path.with_file_name(name))), (Ok(a), Ok(b)) if a == b)
}

/// Proves a mutation destination is beneath a single persisted library root,
/// with no `.`/`..` components and no symlinked ancestor between root and leaf.
pub fn destination_is_confined(destination: &Path, root: &Path) -> bool {
    if !root.is_absolute() || !destination.is_absolute() || !destination.starts_with(root) {
        return false;
    }
    if destination
        .strip_prefix(root)
        .ok()
        .into_iter()
        .flat_map(Path::components)
        .any(|component| {
            matches!(
                component,
                Component::CurDir | Component::ParentDir | Component::Prefix(_)
            )
        })
    {
        return false;
    }
    let Ok(root_meta) = std::fs::symlink_metadata(root) else {
        return false;
    };
    if !root_meta.file_type().is_dir() {
        return false;
    }
    let Some(parent) = destination.parent() else {
        return false;
    };
    let mut current = parent;
    loop {
        if current == root {
            return true;
        }
        match std::fs::symlink_metadata(current) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
        let Some(next) = current.parent() else {
            return false;
        };
        current = next;
    }
}

/// Whether `left` and `right` are on the same filesystem, judged by the device
/// id of the two directories. A missing directory, or a platform without a
/// reliable device comparison, is treated as *not* the same filesystem so a
/// move is refused rather than guessed.
fn same_filesystem(left: Option<&Path>, right: Option<&Path>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let left_dev = std::fs::metadata(left).map(|meta| meta.dev());
        let right_dev = std::fs::metadata(right).map(|meta| meta.dev());
        match (left_dev, right_dev) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (left, right);
        false
    }
}

/// Whether `basename` is safe to rename to: a single component that is not
/// `.`/`..`, empty, or containing a path separator or NUL.
pub fn is_safe_basename(basename: &str) -> bool {
    !basename.is_empty()
        && basename != "."
        && basename != ".."
        && !basename.contains(['/', '\\', '\0'])
}

/// The destination paths that appear more than once in a batch - the only
/// ones that are a *conflict*. A destination targeted by exactly one entry is
/// that entry's own target and is not a conflict.
pub fn batch_destinations(entries: &[TransactionEntry]) -> BTreeSet<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut duplicates: BTreeSet<String> = BTreeSet::new();
    for entry in entries {
        let destination = entry.destination_path.to_string_lossy().into_owned();
        if !seen.insert(destination.clone()) {
            duplicates.insert(destination);
        }
    }
    duplicates
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn entry(source: &Path, destination: &Path) -> TransactionEntry {
        TransactionEntry {
            source_path: source.to_path_buf(),
            destination_path: destination.to_path_buf(),
            original_basename: source
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            proposed_basename: destination
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            identity: super::super::identity::capture_identity(source).unwrap(),
            operation: Default::default(),
            preflight_passed: false,
            preflight_failures: Vec::new(),
            state: super::super::model::EntryState::Planned,
            failure_reason: None,
            applied_at_unix: None,
            rolled_back_at_unix: None,
            unknown: Default::default(),
        }
    }

    fn options<'a>(
        approved: &'a BTreeSet<String>,
        trusted: &'a TrustedRoots,
        destinations: &'a BTreeSet<String>,
        generation: u64,
    ) -> PreflightOptions<'a> {
        PreflightOptions {
            plan_generation: generation,
            current_generation: generation,
            approved_paths: approved,
            trusted,
            batch_destinations: destinations,
            directory_policy: DirectoryPolicy::SameDirectory,
            allow_symlink_source: false,
        }
    }

    #[test]
    fn a_clean_regular_file_passes() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.bin");
        std::fs::write(&source, b"data").unwrap();
        let destination = dir.path().join("b.bin");
        let entry = entry(&source, &destination);
        let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
        let trusted = TrustedRoots::from_paths([dir.path()]);
        // No destination is duplicated in the batch.
        let destinations = BTreeSet::new();
        let result = run_preflight(&entry, &options(&approved, &trusted, &destinations, 1));
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn create_symlink_allows_a_source_outside_its_destination_root() {
        let source_root = tempfile::tempdir().unwrap();
        let library_root = tempfile::tempdir().unwrap();
        let source = source_root.path().join("Game.iso");
        std::fs::write(&source, b"game").unwrap();
        let destination = library_root.path().join("PlayStation/Game.iso");
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        let mut entry = entry(&source, &destination);
        entry.operation = TransactionOperation::CreateSymlink {
            expected_target: source.clone(),
            destination_root: library_root.path().to_path_buf(),
        };
        let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
        // The library root is deliberately absent: it is mutation authority,
        // not source trust.
        let trusted = TrustedRoots::from_paths([source_root.path()]);
        let result = run_preflight(&entry, &options(&approved, &trusted, &BTreeSet::new(), 1));
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn create_symlink_rejects_destinations_outside_its_persisted_root() {
        let source_root = tempfile::tempdir().unwrap();
        let library_root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let source = source_root.path().join("Game.iso");
        std::fs::write(&source, b"game").unwrap();
        let destination = outside.path().join("Game.iso");
        let mut entry = entry(&source, &destination);
        entry.operation = TransactionOperation::CreateSymlink {
            expected_target: source.clone(),
            destination_root: library_root.path().to_path_buf(),
        };
        let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
        let trusted = TrustedRoots::from_paths([source_root.path()]);
        let result = run_preflight(&entry, &options(&approved, &trusted, &BTreeSet::new(), 1));
        assert!(
            matches!(result, Err(ref failures) if failures.contains(&PreflightFailure::OutsideTrustedRoot))
        );
    }

    #[test]
    fn create_symlink_refuses_an_exact_existing_link_without_ownership_proof() {
        let source_root = tempfile::tempdir().unwrap();
        let library_root = tempfile::tempdir().unwrap();
        let source = source_root.path().join("Game.iso");
        std::fs::write(&source, b"game").unwrap();
        let destination = library_root.path().join("Game.iso");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&source, &destination).unwrap();
        let mut entry = entry(&source, &destination);
        entry.operation = TransactionOperation::CreateSymlink {
            expected_target: source.clone(),
            destination_root: library_root.path().to_path_buf(),
        };
        let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
        let trusted = TrustedRoots::from_paths([source_root.path()]);
        let result = run_preflight(&entry, &options(&approved, &trusted, &BTreeSet::new(), 1));
        assert!(
            matches!(result, Err(ref failures) if failures.contains(&PreflightFailure::DestinationExists { name: "Game.iso".into() })),
            "{result:?}"
        );
    }

    #[test]
    fn a_missing_source_fails() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("gone.bin");
        let destination = dir.path().join("b.bin");
        // The entry was reviewed while the file existed; it is gone by the
        // time preflight runs.
        std::fs::write(&source, b"data").unwrap();
        let entry = entry(&source, &destination);
        std::fs::remove_file(&source).unwrap();
        let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
        let trusted = TrustedRoots::from_paths([dir.path()]);
        let destinations = BTreeSet::new();
        let result = run_preflight(&entry, &options(&approved, &trusted, &destinations, 1));
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .iter()
                .any(|f| f == &PreflightFailure::SourceMissing)
        );
    }

    #[test]
    fn an_existing_destination_fails() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.bin");
        std::fs::write(&source, b"data").unwrap();
        let destination = dir.path().join("b.bin");
        std::fs::write(&destination, b"taken").unwrap();
        let entry = entry(&source, &destination);
        let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
        let trusted = TrustedRoots::from_paths([dir.path()]);
        let destinations = BTreeSet::new();
        let result = run_preflight(&entry, &options(&approved, &trusted, &destinations, 1));
        assert!(result.unwrap_err().iter().any(|f| f
            == &PreflightFailure::DestinationExists {
                name: "b.bin".into()
            }));
    }

    #[test]
    fn a_name_that_differs_only_in_capital_letters_names_both_files() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.bin");
        std::fs::write(&source, b"data").unwrap();
        std::fs::write(dir.path().join("GAME.bin"), b"other").unwrap();
        let _insensitive = ForcedCase::insensitive();
        let entry = entry(&source, &dir.path().join("Game.bin"));
        let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
        let trusted = TrustedRoots::from_paths([dir.path()]);
        let failures =
            run_preflight(&entry, &options(&approved, &trusted, &BTreeSet::new(), 1)).unwrap_err();
        let reason = failures[0].reason();
        assert!(reason.contains("\"GAME.bin\""), "{reason}");
        assert!(reason.contains("\"Game.bin\""), "{reason}");
        assert!(says_name_is_taken(&reason));
        assert!(!says_name_is_taken(
            &PreflightFailure::SourceMissing.reason()
        ));
        // On a drive that ignores capital letters the new name itself leads
        // to that file; one file with two names stands in for it here.
        std::fs::hard_link(dir.path().join("GAME.bin"), dir.path().join("Game.bin")).unwrap();
        let failures =
            run_preflight(&entry, &options(&approved, &trusted, &BTreeSet::new(), 1)).unwrap_err();
        assert_eq!(failures[0].reason(), reason);
    }

    #[test]
    fn a_symlink_substitution_fails() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.bin");
        std::fs::write(&source, b"data").unwrap();
        let entry = entry(&source, &dir.path().join("b.bin"));
        std::fs::remove_file(&source).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), &source).unwrap();
        let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
        let trusted = TrustedRoots::from_paths([dir.path()]);
        let destinations = BTreeSet::new();
        let result = run_preflight(&entry, &options(&approved, &trusted, &destinations, 1));
        assert!(
            result
                .unwrap_err()
                .iter()
                .any(|f| f == &PreflightFailure::SourceIsSymlink)
        );
    }

    #[test]
    fn same_filesystem_policy_refuses_a_different_device_destination() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("a.bin");
            std::fs::write(&source, b"data").unwrap();
            let proc = std::path::Path::new("/proc");
            let dir_dev = std::fs::metadata(dir.path()).map(|m| m.dev()).ok();
            let proc_dev = std::fs::metadata(proc).map(|m| m.dev()).ok();
            if dir_dev.is_none() || proc_dev.is_none() || dir_dev == proc_dev {
                // No second filesystem observable in this environment; the
                // refusal path is covered by the organiser integration test.
                return;
            }
            let destination = proc.join("archivefs-crossfs-test").join("a.bin");
            let entry = entry(&source, &destination);
            let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
            let trusted = TrustedRoots::from_paths([dir.path()]);
            let destinations = BTreeSet::new();
            let mut opts = options(&approved, &trusted, &destinations, 1);
            opts.directory_policy = DirectoryPolicy::SameFilesystem;
            let failures = run_preflight(&entry, &opts).unwrap_err();
            assert!(
                failures
                    .iter()
                    .any(|f| f == &PreflightFailure::DestinationOnDifferentFilesystem),
                "{failures:?}"
            );
        }
    }

    #[test]
    fn a_stale_generation_fails() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.bin");
        std::fs::write(&source, b"data").unwrap();
        let destination = dir.path().join("b.bin");
        let entry = entry(&source, &destination);
        let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
        let trusted = TrustedRoots::from_paths([dir.path()]);
        let destinations = BTreeSet::new();
        let mut opts = options(&approved, &trusted, &destinations, 1);
        opts.current_generation = 2;
        assert!(
            run_preflight(&entry, &opts)
                .unwrap_err()
                .iter()
                .any(|f| matches!(f, PreflightFailure::GenerationMismatch { .. }))
        );
    }

    #[test]
    fn outside_trusted_roots_fails() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let source = outside.path().join("a.bin");
        std::fs::write(&source, b"data").unwrap();
        let destination = outside.path().join("b.bin");
        let entry = entry(&source, &destination);
        let approved = BTreeSet::from([source.to_string_lossy().into_owned()]);
        let trusted = TrustedRoots::from_paths([dir.path()]);
        let destinations = BTreeSet::new();
        let result = run_preflight(&entry, &options(&approved, &trusted, &destinations, 1));
        assert!(
            result
                .unwrap_err()
                .iter()
                .any(|f| f == &PreflightFailure::OutsideTrustedRoot)
        );
    }

    #[test]
    fn an_unapproved_proposal_fails() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.bin");
        std::fs::write(&source, b"data").unwrap();
        let destination = dir.path().join("b.bin");
        let entry = entry(&source, &destination);
        let approved = BTreeSet::new();
        let trusted = TrustedRoots::from_paths([dir.path()]);
        let destinations = BTreeSet::new();
        let result = run_preflight(&entry, &options(&approved, &trusted, &destinations, 1));
        assert!(
            result
                .unwrap_err()
                .iter()
                .any(|f| f == &PreflightFailure::NotApproved)
        );
    }
}

thread_local! {
    static CASE_BY_FOLDER: std::cell::RefCell<HashMap<(u64, std::path::PathBuf), bool>> =
        std::cell::RefCell::new(HashMap::new());
}

#[cfg(test)]
thread_local! {
    static FORCED_CASE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Tests: answer every folder as case-insensitive (`true`) or sensitive
/// until the returned guard drops, whatever drive the test runs on.
#[cfg(test)]
pub(crate) struct ForcedCase;

#[cfg(test)]
impl ForcedCase {
    pub(crate) fn insensitive() -> Self {
        FORCED_CASE.with(|forced| forced.set(Some(true)));
        Self
    }
}

#[cfg(test)]
impl Drop for ForcedCase {
    fn drop(&mut self) {
        FORCED_CASE.with(|forced| forced.set(None));
    }
}

/// Whether two names in `folder` that differ only by case are the same file
/// there (a case-insensitive drive such as exFAT, NTFS, or a case-folded
/// folder). On a case-sensitive drive such as ext4 they are two files and the
/// one is no collision with the other. Read only: a name already in the
/// folder is looked up again with its case swapped, and the two answers
/// compared by device and inode. Unknown (no name with letters, or nothing
/// readable) counts as insensitive, the safe answer for a rename.
pub(crate) fn folder_ignores_case(folder: &Path) -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED_CASE.with(std::cell::Cell::get) {
        return forced;
    }
    use std::os::unix::fs::MetadataExt;
    // A drive mounted later at the same path has another device number.
    // A folder that is not there yet (a rename about to make it) is not
    // remembered: the answer comes once it exists.
    let Ok(meta) = std::fs::metadata(folder) else {
        return true;
    };
    let key = (meta.dev(), folder.to_path_buf());
    if let Some(known) = CASE_BY_FOLDER.with(|map| map.borrow().get(&key).copied()) {
        return known;
    }
    let found = probe_ignores_case(folder);
    CASE_BY_FOLDER.with(|map| map.borrow_mut().insert(key, found));
    found
}

fn probe_ignores_case(folder: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = std::fs::read_dir(folder) else {
        return true;
    };
    for entry in entries.flatten().take(64) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let swapped: String = name
            .chars()
            .map(|c| {
                if c.is_lowercase() {
                    c.to_uppercase().next().unwrap_or(c)
                } else if c.is_uppercase() {
                    c.to_lowercase().next().unwrap_or(c)
                } else {
                    c
                }
            })
            .collect();
        if swapped == name {
            continue;
        }
        let Ok(own) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        return match std::fs::symlink_metadata(folder.join(&swapped)) {
            Ok(other) => other.dev() == own.dev() && other.ino() == own.ino(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => true,
        };
    }
    true
}

#[cfg(test)]
mod case_probe_tests {
    use super::folder_ignores_case;

    #[test]
    fn a_case_sensitive_folder_is_told_from_the_name_alone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Game.nes"), b"x").unwrap();
        // The test drive is ext4 or tmpfs: case-sensitive. Where it is not,
        // the swapped name is the same file and the answer is true.
        let sensitive = !dir.path().join("gAME.NES").exists();
        assert_eq!(folder_ignores_case(dir.path()), !sensitive);
        // Two files differing only by case prove it on their own.
        if sensitive {
            let other = tempfile::tempdir().unwrap();
            std::fs::write(other.path().join("Game.nes"), b"a").unwrap();
            std::fs::write(other.path().join("gAME.NES"), b"b").unwrap();
            assert!(!folder_ignores_case(other.path()));
        }
    }

    #[test]
    fn a_folder_with_no_name_to_swap_counts_as_insensitive() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("1234"), b"x").unwrap();
        assert!(folder_ignores_case(dir.path()));
    }
}

/// Why a wanted name could not be given, as data: the two files, what kind of
/// clash it is and what is known of their contents. Words are written from it
/// elsewhere. A clash does not make two games duplicates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameConflict {
    pub wanted: std::path::PathBuf,
    pub existing: std::path::PathBuf,
    pub kind: ConflictKind,
    pub known: ContentKnowledge,
}

/// The kinds of clash over a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    /// Only the capital letters differ and it is the same file: renamed through
    /// a free temporary name, never a conflict.
    SameFileCaseOnly,
    /// A different file whose name differs only by case, in a folder that
    /// ignores case (the two cannot exist side by side).
    DifferentFileCaseInsensitiveDrive,
    /// A different file already has the name.
    DifferentFile,
    /// Keep both was asked for but the folder cannot reserve a name without
    /// the chance of an overwrite.
    NumberNeededNotSupported,
}

/// What stored evidence says of the two files' contents; files are not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKnowledge {
    Identical,
    DifferentContents,
    DifferentRelease,
    DifferentFormat,
    NotCompared,
}

thread_local! {
    static CANONICAL_FOLDERS: std::cell::RefCell<Option<std::collections::HashMap<std::path::PathBuf, Option<std::path::PathBuf>>>> =
        const { std::cell::RefCell::new(None) };
}

/// While held, the up-front check of a whole batch remembers each folder's
/// canonical answer: the entries of a batch share their folders, and a
/// canonicalize is one `readlink` per path component. The check just before
/// each move is made outside it, always fresh.
pub struct BatchCanonical(());

impl BatchCanonical {
    pub fn enter() -> Self {
        CANONICAL_FOLDERS
            .with(|cache| *cache.borrow_mut() = Some(std::collections::HashMap::new()));
        Self(())
    }
}

impl Drop for BatchCanonical {
    fn drop(&mut self) {
        CANONICAL_FOLDERS.with(|cache| *cache.borrow_mut() = None);
    }
}

fn canonical_folder(folder: &Path) -> Option<std::path::PathBuf> {
    let remembered = CANONICAL_FOLDERS.with(|cache| {
        cache
            .borrow()
            .as_ref()
            .and_then(|known| known.get(folder).cloned())
    });
    if let Some(answer) = remembered {
        return answer;
    }
    let answer = std::fs::canonicalize(folder).ok();
    CANONICAL_FOLDERS.with(|cache| {
        if let Some(known) = cache.borrow_mut().as_mut() {
            known.insert(folder.to_path_buf(), answer.clone());
        }
    });
    answer
}
