//! The playlist repair as a window uses it: where the lists, the library and
//! the journals are, one preview, one apply, one Undo, and what was done.
//! Every step works from what EmuWiz already has on record: no scan.

use super::apply::{self, Applied, Record, Undone};
use super::page::Page;
use super::{
    Disk, PlaylistRead, Preview, Proof, Unread, library, logs, page, preview, read_playlist,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Where everything is.
#[derive(Debug, Clone)]
pub struct Sources {
    /// Folders holding `*.lpl` (and their `builtin` folder).
    pub lists: Vec<PathBuf>,
    pub library: PathBuf,
    pub journal: PathBuf,
    /// Where the record of each repair is kept.
    pub records: PathBuf,
}

impl Sources {
    /// The front end's folders under `home`, and EmuWiz's own.
    pub fn current(home: &Path) -> Result<Self, String> {
        let library = crate::default_database_path().map_err(|error| error.to_string())?;
        let data = library
            .parent()
            .ok_or("EmuWiz's data folder is not known")?
            .to_path_buf();
        Ok(Self {
            lists: crate::retroarch_playlist_relink::playlist_dirs(home),
            journal: data.join(crate::dat::rename_apply::journal::RENAME_TRANSACTIONS_DIRECTORY),
            records: data.join("playlist-repairs"),
            library,
        })
    }
}

/// What one preview found.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub lists: Vec<PlaylistRead>,
    pub unread: Vec<Unread>,
    pub preview: Preview,
    pub page: Page,
}

fn lists_in(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let is_dir = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_dir());
        if is_dir {
            // Favourites and history live in `builtin`; logs and thumbnails
            // in the other folders are not playlists.
            if path.file_name().is_some_and(|name| name == "builtin") {
                lists_in(&path, found);
            }
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lpl"))
        {
            found.push(path);
        }
    }
}

/// Reads the lists and the records, and judges every entry whose file is gone.
/// Read only; the game folders are only asked whether a file is there.
pub fn load(sources: &Sources) -> Result<Loaded, String> {
    let mut files = Vec::new();
    for dir in &sources.lists {
        lists_in(dir, &mut files);
    }
    files.sort();
    files.dedup();
    let (mut lists, mut unread) = (Vec::new(), Vec::new());
    for file in &files {
        match read_playlist(file) {
            Ok(list) => lists.push(list),
            Err(why) => unread.push(why),
        }
    }
    let evidence = library::evidence(&sources.library, &sources.journal)?;
    let exists = |path: &Path| std::fs::metadata(path).is_ok();
    let size_of = |path: &Path| std::fs::metadata(path).ok().map(|meta| meta.len());
    let result = preview(
        &lists,
        &evidence,
        &Disk {
            exists: &exists,
            size_of: &size_of,
        },
    );
    let shown = page::page(&result, &lists, &unread);
    Ok(Loaded {
        lists,
        unread,
        preview: result,
        page: shown,
    })
}

/// Writes what is ticked: every line of a tier that is not in `unticked`.
/// Nothing is written while the front end runs.
pub fn apply_chosen(
    sources: &Sources,
    loaded: &Loaded,
    unticked: &BTreeSet<Proof>,
    operation: &str,
    now: u64,
) -> Result<Applied, String> {
    let plans = apply::plans(&loaded.preview, &loaded.lists, unticked);
    let running = crate::retroarch_playlist_relink::retroarch_is_running();
    std::fs::create_dir_all(&sources.records)
        .map_err(|error| format!("the repair's records folder could not be made: {error}"))?;
    apply::apply_watching(
        &sources.records,
        operation,
        &plans,
        running,
        &crate::retroarch_playlist_relink::retroarch_is_running,
        now,
        &logs::beside,
    )
}

/// Takes one repair back.
pub fn undo(sources: &Sources, operation: &str, now: u64) -> Result<Undone, String> {
    let running = crate::retroarch_playlist_relink::retroarch_is_running();
    apply::undo(&sources.records, operation, running, now)
}

/// Every repair done, newest first, for History.
#[must_use]
pub fn history(sources: &Sources) -> Vec<Record> {
    apply::records(&sources.records)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(dir: &Path) -> Sources {
        Sources {
            lists: vec![dir.join("playlists")],
            library: dir.join("library.sqlite3"),
            journal: dir.join("journal"),
            records: dir.join("records"),
        }
    }

    #[test]
    fn a_missing_library_is_said_and_nothing_is_read_or_written() {
        let dir = tempfile::tempdir().unwrap();
        let sources = sources(dir.path());
        assert!(load(&sources).is_err());
        assert!(!sources.records.exists());
        assert!(history(&sources).is_empty());
    }

    #[test]
    fn nothing_is_written_while_the_front_end_runs_and_no_record_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let sources = sources(dir.path());
        let loaded = Loaded {
            lists: Vec::new(),
            unread: Vec::new(),
            preview: Preview::default(),
            page: Page::default(),
        };
        crate::retroarch_playlist_relink::PRETEND_RUNNING.with(|flag| flag.set(true));
        let refused = apply_chosen(&sources, &loaded, &BTreeSet::new(), "pr-1", 1);
        crate::retroarch_playlist_relink::PRETEND_RUNNING.with(|flag| flag.set(false));
        assert_eq!(refused.unwrap_err(), apply::RUNNING);
        assert!(history(&sources).is_empty());
    }

    #[test]
    fn every_list_has_the_logs_of_its_own_retroarch() {
        let dir = tempfile::tempdir().unwrap();
        let (native, flatpak) = (dir.path().join("native"), dir.path().join("flatpak"));
        assert_eq!(logs::beside(&native.join("playlists/a.lpl")), None);
        for install in [&native, &flatpak] {
            let logs = install.join("playlists/logs");
            std::fs::create_dir_all(&logs).unwrap();
            for list in [
                "playlists/a.lpl",
                "playlists/builtin/content_history.lpl",
                "content_history.lpl",
            ] {
                assert_eq!(logs::beside(&install.join(list)), Some(logs.clone()));
            }
        }
    }
}
