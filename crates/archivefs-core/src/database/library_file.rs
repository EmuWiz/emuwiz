//! Which file the library is, and which files EmuWiz itself has put in its
//! place. A rename or move remembers the library it was recorded in; undoing
//! a repair, a restore and undoing a restore put another file there, and the
//! finished receipts of those say so.
use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{journal_recovery, restore};

/// A filesystem's own identity, which a restart does not change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryFilesystem {
    pub filesystem_type: i64,
    pub filesystem_id: Vec<u8>,
}

/// One library file, recognised without reading it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryFile {
    pub device: u64,
    pub inode: u64,
    /// Absent in older records and where the filesystem has no identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<LibraryFilesystem>,
}

/// EmuWiz put `after` where `before` was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryReplacement {
    pub before: LibraryFile,
    pub after: LibraryFile,
}

impl LibraryFile {
    /// The regular file at `path` (never what a link there points to).
    /// Closing an ordinary descriptor of the library would drop the locks
    /// this process holds on it; an `O_PATH` one leaves them alone.
    pub(crate) fn at(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::other("it is not a regular file"));
        }
        let filesystem = crate::catalogue_health::filesystem(&file)
            .ok()
            .filter(|(_, id)| crate::catalogue_health::own_filesystem_id(metadata.dev(), id))
            .map(|(filesystem_type, filesystem_id)| LibraryFilesystem {
                filesystem_type,
                filesystem_id,
            });
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            filesystem,
        })
    }

    /// Whether both are the same file. The drive's number, which a restart
    /// may change, counts only where a filesystem identity is missing.
    pub(crate) fn is(&self, other: &Self) -> bool {
        self.inode == other.inode
            && match (&self.filesystem, &other.filesystem) {
                (Some(one), Some(two)) => one == two,
                _ => self.device == other.device,
            }
    }
}

/// Whether finished receipts beside `library` prove, step by step, that
/// EmuWiz itself put `live` where `recorded` once was.
pub(crate) fn put_there_by_emuwiz(
    library: &Path,
    recorded: &LibraryFile,
    live: &LibraryFile,
) -> bool {
    let mut steps = journal_recovery::replacements(library);
    steps.extend(restore::replacements(library));
    let mut reached = vec![recorded.clone()];
    let mut next = 0;
    while next < reached.len() {
        for step in &steps {
            if step.before.is(&reached[next]) && !reached.iter().any(|file| file.is(&step.after)) {
                if step.after.is(live) {
                    return true;
                }
                reached.push(step.after.clone());
            }
        }
        next += 1;
    }
    false
}

/// Whether a receipt that names `recorded` is about `library`, also when one
/// of them goes through a link.
pub(super) fn names(recorded: &Path, library: &Path) -> bool {
    recorded == library
        || matches!(
            (recorded.canonicalize(), library.canonicalize()),
            (Ok(one), Ok(two)) if one == two
        )
}
