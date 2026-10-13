//! Regular-file move durability. Does not grant filesystem or receipt authority.
//! Existing confinement, identity checks and no-clobber semantics remain required.
use super::noclobber::{NoClobberError, rename_noreplace};
use std::path::Path;

#[derive(Debug)]
pub(super) enum MoveError {
    Before(NoClobberError),
    /// The move may have completed but synchronization/binding could not be confirmed.
    /// Keep its intent and require reconciliation; never report a skipped move.
    After(String),
}
impl std::fmt::Display for MoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Before(e) => e.fmt(f),
            Self::After(e) => write!(f, "move durability uncertain: {e}"),
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{
        fs::{self, File, OpenOptions},
        io,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
        path::PathBuf,
    };
    struct Parent {
        file: File,
        path: PathBuf,
        process: u32,
    }
    impl Parent {
        fn open(path: &Path) -> io::Result<Self> {
            let path = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(path)?;
            let parent = Self {
                file,
                path: path.into(),
                process: std::process::id(),
            };
            parent.bound()?;
            Ok(parent)
        }
        fn bound(&self) -> io::Result<()> {
            let named = fs::symlink_metadata(&self.path)?;
            let held = self.file.metadata()?;
            if self.process != std::process::id()
                || !named.is_dir()
                || (named.dev(), named.ino()) != (held.dev(), held.ino())
            {
                return Err(io::Error::other(
                    "move parent binding or process ownership changed",
                ));
            }
            Ok(())
        }
        fn sync(&self) -> io::Result<()> {
            self.bound()?;
            #[cfg(test)]
            TEST_SYNC.with(|hook| {
                if let Some(hook) = hook.borrow_mut().as_mut() {
                    hook(&self.path)
                } else {
                    Ok(())
                }
            })?;
            self.file.sync_all()?;
            self.bound()
        }
    }
    struct Pair {
        from: Parent,
        to: Parent,
    }
    impl Pair {
        fn open(from: &Path, to: &Path) -> io::Result<Self> {
            Ok(Self {
                from: Parent::open(from)?,
                to: Parent::open(to)?,
            })
        }
        fn sync(&self) -> io::Result<()> {
            self.from.sync()?;
            let a = self.from.file.metadata()?;
            let b = self.to.file.metadata()?;
            if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
                self.to.sync()?;
            }
            self.from.bound()?;
            self.to.bound()
        }
    }
    fn sync_file(path: &Path) -> io::Result<()> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other(
                "durable regular move requires a regular file",
            ));
        }
        file.sync_all()
    }
    pub(super) fn rename(from: &Path, to: &Path, persist_file: bool) -> Result<(), MoveError> {
        let before = |e: io::Error| MoveError::Before(NoClobberError::Io(e.to_string()));
        let parents = Pair::open(from, to).map_err(before)?;
        // Persist the existing file before changing its directory entry.
        if persist_file {
            sync_file(from).map_err(before)?;
        }
        parents.from.bound().map_err(before)?;
        parents.to.bound().map_err(before)?;
        rename_noreplace(from, to).map_err(|e| {
            if fs::symlink_metadata(from).is_err() {
                MoveError::After(format!(
                    "rename result is ambiguous; source is absent or inaccessible: {e}"
                ))
            } else {
                MoveError::Before(e)
            }
        })?;
        // Completion may be checkpointed only after BOTH held parent fds sync.
        parents.sync().map_err(|e| MoveError::After(e.to_string()))
    }
    pub(super) fn reconcile(present: &Path, other: &Path) -> Result<(), String> {
        let run = || -> io::Result<()> {
            let parents = Pair::open(present, other)?;
            sync_file(present)?;
            parents.sync()
        };
        run().map_err(|e| format!("recovered move durability remains unconfirmed: {e}"))
    }
    #[cfg(test)]
    type Hook = Box<dyn FnMut(&Path) -> io::Result<()>>;
    #[cfg(test)]
    thread_local! { static TEST_SYNC: std::cell::RefCell<Option<Hook>> = const { std::cell::RefCell::new(None) }; }
    #[cfg(test)]
    pub(crate) fn with_test_sync_hook<T>(
        hook: impl FnMut(&Path) -> io::Result<()> + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        struct Reset(Option<Hook>);
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_SYNC.with(|h| {
                    h.replace(self.0.take());
                });
            }
        }
        let _reset = Reset(TEST_SYNC.with(|h| h.replace(Some(Box::new(hook)))));
        run()
    }
}
pub(super) fn rename(from: &Path, to: &Path) -> Result<(), MoveError> {
    #[cfg(target_os = "linux")]
    {
        linux::rename(from, to, true)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (from, to);
        Err(MoveError::Before(NoClobberError::UnsupportedPlatform))
    }
}
pub(super) fn reconcile(present: &Path, other: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        linux::reconcile(present, other)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (present, other);
        Err("durable regular move requires Linux".into())
    }
}
#[cfg(all(test, target_os = "linux"))]
pub(crate) use linux::with_test_sync_hook;

/// Preserve the existing no-clobber restoration/opt-in link behaviour without
/// opening or synchronizing a symlink target. Parent binding and sync still run.
pub(super) fn rename_object(from: &Path, to: &Path) -> Result<(), MoveError> {
    #[cfg(target_os = "linux")]
    {
        linux::rename(from, to, false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (from, to);
        Err(MoveError::Before(NoClobberError::UnsupportedPlatform))
    }
}
