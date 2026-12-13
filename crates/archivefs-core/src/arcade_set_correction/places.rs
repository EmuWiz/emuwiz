//! Where a path really leads, told without touching storage that may not
//! answer: each step is compared with the mount table before it is looked at,
//! and links are followed the same way.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use crate::repair::duplicate_storage::{StorageClass, StorageMap};

/// As many links as the kernel follows in one path.
const LINKS: usize = 40;

/// The real location of `path`, when every step towards it is `allowed`.
/// `None` also when there is nothing there.
pub(super) fn real_place(path: &Path, allowed: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut links = 0;
    let mut at = PathBuf::from("/");
    let mut steps: Vec<OsString> = Vec::new();
    let push = |steps: &mut Vec<OsString>, path: &Path| {
        steps.extend(path.components().rev().filter_map(|step| match step {
            Component::Normal(name) => Some(name.to_os_string()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        }));
    };
    push(&mut steps, &std::path::absolute(path).ok()?);
    while let Some(step) = steps.pop() {
        if step == ".." {
            at.pop();
            continue;
        }
        let next = at.join(step);
        if !allowed(&next) {
            return None;
        }
        if !std::fs::symlink_metadata(&next).ok()?.is_symlink() {
            at = next;
            continue;
        }
        links += 1;
        if links > LINKS {
            return None;
        }
        let target = std::fs::read_link(&next).ok()?;
        if target.is_absolute() {
            at = PathBuf::from("/");
        }
        push(&mut steps, &target);
    }
    Some(at)
}

/// The disks of this computer, for a listing nobody asked to reach further.
pub(super) struct LocalDisks<'a> {
    storage: &'a StorageMap,
    points: HashSet<&'a Path>,
}

impl<'a> LocalDisks<'a> {
    pub(super) fn of(storage: &'a StorageMap) -> Self {
        Self {
            storage,
            points: storage.mount_points().collect(),
        }
    }

    pub(super) fn place(&self, path: &Path) -> Option<PathBuf> {
        real_place(path, |step| {
            self.storage.class_of(step) == StorageClass::Local
        })
    }

    /// Whether `path` is refused because of where it leads, and not because
    /// there is nothing there.
    pub(super) fn leads_away(&self, path: &Path) -> bool {
        let refused = std::cell::Cell::new(false);
        real_place(path, |step| {
            let local = self.storage.class_of(step) == StorageClass::Local;
            refused.set(!local);
            local
        })
        .is_none()
            && refused.get()
    }

    /// The same for an entry of a folder already known to be on a local disk:
    /// only a mount or a link leads anywhere else.
    pub(super) fn entry(
        &self,
        folder: &Path,
        name: &OsStr,
        kind: impl FnOnce() -> std::io::Result<std::fs::FileType>,
    ) -> Option<PathBuf> {
        let here = folder.join(name);
        if self.points.contains(here.as_path()) || kind().ok()?.is_symlink() {
            return self.place(&here);
        }
        Some(here)
    }
}
