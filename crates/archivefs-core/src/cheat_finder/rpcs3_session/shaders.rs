//! EmuWiz's own copy of the graphics shaders RPCS3 compiles for a game.
//!
//! A session with a window starts in a fresh profile, so RPCS3 would compile
//! every shader again each time (minutes). EmuWiz keeps its own copy, per
//! game, in its data folder: it is put into the session before the start and
//! taken back after a clean close. The player's own RPCS3 cache is never read
//! or changed.

use std::path::Path;

use super::{copy_tree, tree_bytes};

/// The most a kept copy holds.
pub const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

fn told(p: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", p.display())
}

/// Puts the kept copy `store` (when there is one) at `into`, which must not
/// exist yet. `Ok(false)`: there was nothing to put.
pub fn bring_in(store: &Path, into: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(store) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(format!("{} is not a folder", store.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(told(store, e)),
    }
    if tree_bytes(store)? > MAX_BYTES {
        return Err("EmuWiz's kept shader copy is larger than a session takes".into());
    }
    if let Some(parent) = into.parent() {
        std::fs::create_dir_all(parent).map_err(|e| told(parent, e))?;
    }
    copy_tree(store, into)?;
    Ok(true)
}

/// Keeps the session's shaders at `from` as the copy in `store`: written
/// beside it first and swapped in, so a stop half way leaves the old copy.
pub fn keep_from(from: &Path, store: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(from) {
        Ok(m) if m.is_dir() => {}
        _ => return Ok(()),
    }
    if tree_bytes(from)? > MAX_BYTES {
        return Err("the session's shaders are larger than EmuWiz keeps".into());
    }
    let name = store
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("no folder name")?
        .to_string();
    let parent = store.parent().ok_or("no parent folder")?;
    std::fs::create_dir_all(parent).map_err(|e| told(parent, e))?;
    let (new, old) = (
        parent.join(format!("{name}.new")),
        parent.join(format!("{name}.old")),
    );
    for stale in [&new, &old] {
        if std::fs::symlink_metadata(stale).is_ok() {
            std::fs::remove_dir_all(stale).map_err(|e| told(stale, e))?;
        }
    }
    copy_tree(from, &new)?;
    if std::fs::symlink_metadata(store).is_ok() {
        std::fs::rename(store, &old).map_err(|e| told(store, e))?;
    }
    std::fs::rename(&new, store).map_err(|e| told(&new, e))?;
    if std::fs::symlink_metadata(&old).is_ok() {
        let _ = std::fs::remove_dir_all(&old);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rpcs3-shaders-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn what_a_session_compiled_is_kept_and_brought_into_the_next() {
        let d = dir("roundtrip");
        let session = d.join("s1/cache");
        std::fs::create_dir_all(session.join("shaders")).unwrap();
        std::fs::write(session.join("shaders/a.bin"), b"compiled").unwrap();
        let store = d.join("store/NPEB00526");
        assert_eq!(
            bring_in(&store, &d.join("x/cache")),
            Ok(false),
            "nothing kept yet"
        );
        keep_from(&session, &store).unwrap();
        assert_eq!(bring_in(&store, &d.join("s2/cache")), Ok(true));
        assert_eq!(
            std::fs::read(d.join("s2/cache/shaders/a.bin")).unwrap(),
            b"compiled"
        );
        // A later session replaces the copy whole; no leftovers.
        std::fs::write(session.join("shaders/b.bin"), b"more").unwrap();
        keep_from(&session, &store).unwrap();
        assert!(store.join("shaders/b.bin").is_file());
        let names: Vec<_> = std::fs::read_dir(d.join("store"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_link_in_the_kept_copy_is_refused() {
        let d = dir("link");
        let store = d.join("store/G");
        std::fs::create_dir_all(&store).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", store.join("l")).unwrap();
        assert!(bring_in(&store, &d.join("into")).is_err());
        assert!(!d.join("into/l").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_missing_session_folder_keeps_nothing_and_changes_nothing() {
        let d = dir("none");
        let store = d.join("store/G");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("old"), b"1").unwrap();
        keep_from(&d.join("absent"), &store).unwrap();
        assert!(store.join("old").is_file());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
