//! One unpacking of an archive for every catalogue of a system.
//!
//! A game is matched against each catalogue of its system in turn. A loose file
//! is read once for all of them, but an archive was unpacked again for every
//! one: 22 times for an Amiga package on a system with 22 lists. While a
//! [`Screening`] is alive, what one unpacking found is kept on its thread and
//! used for the next catalogue.
//!
//! It is used only for the same content: every read of an archive starts with
//! a proof of the file (its SHA-256, see [`capture_identity`]), and that has to
//! equal the one the kept result was made from. Only a complete, faultless
//! unpacking is kept. Saving a result is no screening, so it reads the file
//! afresh as before.
//!
//! [`capture_identity`]: crate::dat::rename_apply::capture_identity
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::dat::archive::{ArchiveMemberStatus, ArchivePassOutcome};
use crate::dat::rename_apply::{ObjectIdentity, ObjectKind, identity_matches};

/// Beyond this many members nothing more is kept (some hundred bytes each).
const MOST_MEMBERS: usize = 200_000;

#[derive(Default)]
struct Reads {
    members: usize,
    by_path: HashMap<PathBuf, (ObjectIdentity, &'static str, ArchivePassOutcome)>,
}

thread_local! {
    static READS: RefCell<Option<Reads>> = const { RefCell::new(None) };
}

/// Keeps unpacked results on this thread until dropped.
pub(crate) struct Screening(());

impl Screening {
    pub(crate) fn begin() -> Self {
        READS.with_borrow_mut(|reads| *reads = Some(Reads::default()));
        Self(())
    }
}

impl Drop for Screening {
    fn drop(&mut self) {
        READS.with_borrow_mut(|reads| *reads = None);
    }
}

/// What unpacking `path` found earlier in this screening, when `now` proves the
/// same content: the format and the result.
pub(super) fn recall(
    path: &Path,
    now: &ObjectIdentity,
) -> Option<(&'static str, ArchivePassOutcome)> {
    READS.with_borrow(|reads| {
        let (then, format, pass) = reads.as_ref()?.by_path.get(path)?;
        identity_matches(then, now).then(|| (*format, pass.clone()))
    })
}

/// Keeps `pass`, made from the content `identity` proves, for this screening.
pub(super) fn keep(
    path: &Path,
    identity: &ObjectIdentity,
    format: &'static str,
    pass: &ArchivePassOutcome,
) {
    let faultless = pass.is_complete()
        && !pass
            .members
            .iter()
            .any(|member| matches!(member.status, ArchiveMemberStatus::Corrupt { .. }));
    // The proof of a link covers the link, not the file it leads to.
    if !faultless || identity.kind != ObjectKind::RegularFile || identity.freshness.is_none() {
        return;
    }
    READS.with_borrow_mut(|reads| {
        let Some(reads) = reads.as_mut() else { return };
        if reads.members + pass.members.len() > MOST_MEMBERS {
            return;
        }
        let kept = (identity.clone(), format, pass.clone());
        if let Some((_, _, old)) = reads.by_path.insert(path.to_path_buf(), kept) {
            reads.members -= old.members.len();
        }
        reads.members += pass.members.len();
    });
}

#[cfg(test)]
thread_local! {
    /// Archives unpacked for one catalogue's audit, on this thread.
    pub(crate) static UNPACKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::archive::ArchivePassCompletion;
    use crate::dat::rename_apply::capture_identity;

    fn pass(completion: ArchivePassCompletion) -> ArchivePassOutcome {
        ArchivePassOutcome {
            members: Vec::new(),
            total_members: 0,
            completion,
        }
    }

    #[test]
    fn a_result_is_used_only_in_its_screening_and_for_the_same_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.zip");
        std::fs::write(&path, b"one").unwrap();
        let one = capture_identity(&path).unwrap();
        let complete = pass(ArchivePassCompletion::Complete);
        keep(&path, &one, "zip", &complete);
        assert!(recall(&path, &one).is_none(), "no screening is running");

        let screening = Screening::begin();
        keep(&path, &one, "zip", &complete);
        assert_eq!(recall(&path, &one), Some(("zip", complete.clone())));
        std::fs::write(&path, b"two").unwrap();
        let two = capture_identity(&path).unwrap();
        assert!(recall(&path, &two).is_none());
        drop(screening);
        assert!(recall(&path, &one).is_none());
    }

    #[test]
    fn an_unfinished_unpacking_or_a_link_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.zip");
        std::fs::write(&path, b"one").unwrap();
        let link = dir.path().join("link.zip");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let _screening = Screening::begin();
        let one = capture_identity(&path).unwrap();
        let cancelled = pass(ArchivePassCompletion::Incomplete {
            reason: crate::dat::archive::ArchivePassStopReason::Cancelled,
        });
        keep(&path, &one, "zip", &cancelled);
        assert!(recall(&path, &one).is_none());
        let linked = capture_identity(&link).unwrap();
        keep(
            &link,
            &linked,
            "zip",
            &pass(ArchivePassCompletion::Complete),
        );
        assert!(recall(&link, &linked).is_none());
    }
}
