//! One installed program can be reachable through several spellings: on a
//! merged-/usr system `/bin` is a symlink to `/usr/bin`, so a `PATH` that lists
//! both makes the same `hatari` look like two different executables. Discovery
//! that counts candidates (and refuses "more than one") must count programs, not
//! spellings.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Removes entries that name the same file through different directory
/// spellings. Entries are compared by their canonical path; among entries that
/// share one, the entry whose path already *is* the canonical path is kept
/// (otherwise the first). Entries whose path cannot be canonicalised are always
/// kept, as is the relative order of everything that survives.
///
/// This only collapses aliases of one file. Two distinct installations (for
/// example `/usr/bin/x` and `/opt/x/x`) have different canonical paths and both
/// stay, so genuine ambiguity is still reported.
pub fn dedup_by_real_path<T>(items: &mut Vec<T>, path_of: impl Fn(&T) -> &Path) {
    let real: Vec<Option<PathBuf>> = items
        .iter()
        .map(|item| std::fs::canonicalize(path_of(item)).ok())
        .collect();
    let mut keeper: HashMap<&Path, usize> = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        let Some(canonical) = real[index].as_deref() else {
            continue;
        };
        match keeper.get(canonical) {
            None => {
                keeper.insert(canonical, index);
            }
            Some(&current) => {
                let current_is_canonical = path_of(&items[current]) == canonical;
                if !current_is_canonical && path_of(item) == canonical {
                    keeper.insert(canonical, index);
                }
            }
        }
    }
    let mut index = 0;
    items.retain(|_| {
        let keep = match real[index].as_deref() {
            Some(canonical) => keeper.get(canonical) == Some(&index),
            None => true,
        };
        index += 1;
        keep
    });
}

/// A launcher the player reaches through a link (`~/.local/bin/x64sc` pointing
/// at the real program): the final regular executable it leads to, so that
/// EmuWiz binds and starts that file, never the link. A path that is not a link
/// is returned as it is (the caller's own checks apply). A link is refused when
/// it is dangling or loops, when its target is not a regular executable file, or
/// when its target can be changed by other users (group or world writable).
///
/// # Errors
/// The reason, in plain words, the link cannot be followed safely.
#[cfg(unix)]
pub fn launcher_target(path: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let link = std::fs::symlink_metadata(path)
        .map_err(|error| format!("{} cannot be inspected: {error}", path.display()))?;
    if !link.file_type().is_symlink() {
        return Ok(path.to_path_buf());
    }
    let target = std::fs::canonicalize(path).map_err(|_| {
        format!(
            "{} is a link that leads nowhere (broken or looping)",
            path.display()
        )
    })?;
    let metadata = std::fs::metadata(&target)
        .map_err(|error| format!("{} cannot be inspected: {error}", target.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "{} leads to {}, which is not a program file",
            path.display(),
            target.display()
        ));
    }
    let mode = metadata.permissions().mode();
    if mode & 0o111 == 0 {
        return Err(format!(
            "{} leads to {}, which cannot be run",
            path.display(),
            target.display()
        ));
    }
    // The program may be the person's own or a system file (root's), and
    // nobody else may be able to change it: the one shared rule.
    let verdict = crate::only_owner_writes::judge_open_file(
        &std::fs::File::open(&target)
            .map_err(|error| format!("{} cannot be opened: {error}", target.display()))?,
        true,
    );
    if !verdict.is_safe() {
        if verdict == crate::only_owner_writes::Verdict::OwnerNotShown {
            return Err(format!(
                "{} leads to {}, whose owner cannot be identified from in here",
                path.display(),
                target.display()
            ));
        }
        return Err(if verdict.others_can_write() {
            format!(
                "{} leads to {}, which other users on this computer can change",
                path.display(),
                target.display()
            )
        } else {
            format!(
                "{} leads to {}, which its group may change; EmuWiz could not confirm that group is yours alone",
                path.display(),
                target.display()
            )
        });
    }
    Ok(target)
}

#[cfg(not(unix))]
pub fn launcher_target(path: &Path) -> Result<PathBuf, String> {
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn directory_alias_collapses_to_the_canonical_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("usr_bin");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("tool"), b"x").unwrap();
        let alias = dir.path().join("bin");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let canonical = std::fs::canonicalize(real.join("tool")).unwrap();

        // The alias sorts first, as /bin/hatari sorts before /usr/bin/hatari.
        let mut paths = vec![alias.join("tool"), canonical.clone()];
        dedup_by_real_path(&mut paths, |p| p.as_path());
        assert_eq!(paths, vec![canonical]);
    }

    #[test]
    fn distinct_installations_both_stay() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("a");
        let two = dir.path().join("b");
        std::fs::write(&one, b"1").unwrap();
        std::fs::write(&two, b"2").unwrap();
        let mut paths = vec![one.clone(), two.clone()];
        dedup_by_real_path(&mut paths, |p| p.as_path());
        assert_eq!(paths, vec![one, two]);
    }

    #[test]
    fn missing_paths_are_kept_untouched() {
        let mut paths = vec![
            PathBuf::from("/nonexistent/a"),
            PathBuf::from("/nonexistent/b"),
        ];
        dedup_by_real_path(&mut paths, |p| p.as_path());
        assert_eq!(paths.len(), 2);
    }

    #[cfg(unix)]
    fn program(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_launcher_link_leads_to_its_regular_program_and_unsafe_ones_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real-program");
        program(&real, 0o755);
        let link = dir.path().join("launcher");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // A link resolves to the final file; a plain file stays as it is.
        assert_eq!(
            launcher_target(&link).unwrap(),
            std::fs::canonicalize(&real).unwrap()
        );
        assert_eq!(launcher_target(&real).unwrap(), real);
        // Dangling, looping, not executable, not a file, writable by others.
        let dangling = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path().join("missing"), &dangling).unwrap();
        assert!(launcher_target(&dangling).unwrap_err().contains("nowhere"));
        let (a, b) = (dir.path().join("loop-a"), dir.path().join("loop-b"));
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        assert!(launcher_target(&a).unwrap_err().contains("nowhere"));
        let plain = dir.path().join("plain");
        program(&plain, 0o644);
        let to_plain = dir.path().join("to-plain");
        std::os::unix::fs::symlink(&plain, &to_plain).unwrap();
        assert!(
            launcher_target(&to_plain)
                .unwrap_err()
                .contains("cannot be run")
        );
        let to_dir = dir.path().join("to-dir");
        std::os::unix::fs::symlink(dir.path(), &to_dir).unwrap();
        assert!(
            launcher_target(&to_dir)
                .unwrap_err()
                .contains("not a program file")
        );
        let open = dir.path().join("open");
        program(&open, 0o757);
        let to_open = dir.path().join("to-open");
        std::os::unix::fs::symlink(&open, &to_open).unwrap();
        assert!(
            launcher_target(&to_open)
                .unwrap_err()
                .contains("other users")
        );
    }
}
