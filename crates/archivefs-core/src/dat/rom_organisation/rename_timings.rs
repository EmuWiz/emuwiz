//! How long the parts of each rename step took, kept in a small file beside
//! the History folder: what the window prints is lost when it closes, and a
//! slow rename could then only be explained by repeating it. Times and counts
//! only, never a name or a folder. Writing it never fails or delays a rename.

use std::path::{Path, PathBuf};

/// The file is cut back to its newest half when it grows past this.
const LARGEST: u64 = 64 * 1024;

/// Where the times for `journal_dir` are kept: beside it, so journal readers
/// never see the file.
pub fn file_for(journal_dir: &Path) -> PathBuf {
    let name = journal_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "journal".into());
    journal_dir.with_file_name(format!("{name}-timings.txt"))
}

/// Adds `line` with the time it was written, best effort.
pub(super) fn note(journal_dir: &Path, line: &str) {
    log::info!("{line}");
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs());
    if let Err(error) = add(&file_for(journal_dir), &format!("{seconds} {line}\n")) {
        log::debug!("the rename's times were not kept: {error}");
    }
}

fn add(path: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > LARGEST) {
        let all = std::fs::read_to_string(path)?;
        let half = all.len() / 2;
        let from = all
            .char_indices()
            .find(|(at, c)| *at >= half && *c == '\n')
            .map_or(all.len(), |(at, _)| at + 1);
        crate::atomic_write_text(path, &all[from..]).map_err(std::io::Error::other)?;
    }
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?
        .write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::{LARGEST, file_for, note};

    #[test]
    fn the_times_are_kept_beside_history_and_never_grow_without_end() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("rename-transactions");
        for step in 0..3_000 {
            note(&journal, &format!("step {step}: 49 moves, checks 0.1 s"));
        }
        let kept = std::fs::read_to_string(file_for(&journal)).unwrap();
        assert!(kept.len() as u64 <= LARGEST + 100, "{}", kept.len());
        assert!(kept.ends_with("step 2999: 49 moves, checks 0.1 s\n"));
        assert!(
            kept.lines().all(|line| line.contains(" step ")),
            "whole lines"
        );
        assert!(!journal.exists(), "nothing is made in the History folder");
    }

    #[test]
    fn a_link_in_its_place_is_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("rename-transactions");
        let other = dir.path().join("other.txt");
        std::fs::write(&other, "mine").unwrap();
        std::os::unix::fs::symlink(&other, file_for(&journal)).unwrap();
        note(&journal, "step 1");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "mine");
    }
}
