//! What happened to the copies installed beside, kept for History in words:
//! one JSON line per event in `<data>/emulators/version-history.jsonl`
//! (0600, never through a link, the newest 500 kept). The workers write it
//! BEFORE their result is sent, and the recovery at start writes it too, so
//! nothing is lost when the person has left the page or EmuWiz was closed. A
//! failure to write it never fails the thing it describes (the caller logs).
use super::*;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

const FILE: &str = "version-history.jsonl";
const KEEP: usize = 500;
/// Never read more than this (the file holds at most `KEEP` short lines).
const READ_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BesideEventKind {
    Installed,
    InstallCancelled,
    InstallFailed,
    Undone,
    UndoFailed,
    InterruptedFinished,
    InterruptedRemoved,
    InterruptedUndoFinished,
    LeftAsItWas,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BesideEvent {
    pub at_unix: u64,
    pub emulator_id: String,
    pub version: Option<String>,
    pub kind: BesideEventKind,
    /// Plain words, ready to show.
    pub sentence: String,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The event for the result of an installation: cancelled is told apart from
/// failed by the caller (the Cancel it pressed), never by a mark of the page.
#[must_use]
pub fn install_event(
    emulator_id: &str,
    version: Option<String>,
    ok: bool,
    cancelled: bool,
    sentence: String,
) -> BesideEvent {
    let kind = if ok {
        BesideEventKind::Installed
    } else if cancelled {
        BesideEventKind::InstallCancelled
    } else {
        BesideEventKind::InstallFailed
    };
    BesideEvent {
        at_unix: now(),
        emulator_id: emulator_id.to_string(),
        version,
        kind,
        sentence,
    }
}

/// The event for the result of an Undo.
#[must_use]
pub fn undo_event(
    emulator_id: &str,
    version: Option<String>,
    ok: bool,
    sentence: String,
) -> BesideEvent {
    BesideEvent {
        at_unix: now(),
        emulator_id: emulator_id.to_string(),
        version,
        kind: if ok {
            BesideEventKind::Undone
        } else {
            BesideEventKind::UndoFailed
        },
        sentence,
    }
}

fn history_path(data_root: &Path) -> io::Result<PathBuf> {
    let folder = data_root.join("emulators");
    match fs::symlink_metadata(&folder) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(io::Error::other(
                "the emulators folder is not a real folder",
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new().mode(0o700).create(&folder)?;
        }
        Err(e) => return Err(e),
    }
    Ok(folder.join(FILE))
}

/// Reads the file whole, bounded; a link or a non-file is refused.
fn read_lines(path: &Path) -> io::Result<Vec<String>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
        Ok(m) if !m.is_file() => return Err(io::Error::other("the history is not a plain file")),
        Ok(_) => {}
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let mut text = String::new();
    file.take(READ_LIMIT).read_to_string(&mut text)?;
    Ok(text.lines().map(str::to_string).collect())
}

/// Appends one event as one line (0600, never through a link) and keeps the
/// newest 500.
pub fn record_beside_event(data_root: &Path, event: &BesideEvent) -> io::Result<()> {
    let path = history_path(data_root)?;
    let mut line = serde_json::to_string(event).map_err(io::Error::other)?;
    line.push('\n');
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("the history is not a plain file"));
    }
    file.write_all(line.as_bytes())?;
    file.sync_all()?;
    drop(file);
    let lines = read_lines(&path)?;
    if lines.len() > KEEP {
        let kept = lines[lines.len() - KEEP..].join("\n") + "\n";
        let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let written = out.write_all(kept.as_bytes()).and_then(|()| out.sync_all());
        drop(out);
        if let Err(e) = written.and_then(|()| fs::rename(&temporary, &path)) {
            let _ = fs::remove_file(&temporary);
            return Err(e);
        }
    }
    Ok(())
}

/// The recorded events, newest first. A damaged line is skipped; a missing
/// file is an empty list; a link in place of the file is refused.
pub fn read_beside_events(data_root: &Path) -> io::Result<Vec<BesideEvent>> {
    let path = data_root.join("emulators").join(FILE);
    let mut events: Vec<BesideEvent> = read_lines(&path)?
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    events.reverse();
    Ok(events)
}

/// Records what the recovery at start did, once per thing: an item that only
/// repeats the newest "left as it was" of the same emulator is not written
/// again each time the page is opened. Returns how many lines were written.
pub fn record_recovery(data_root: &Path, results: &[(String, String, BesideRecovery)]) -> usize {
    let mut written = 0;
    for (emulator_id, name, what) in results {
        let (kind, sentence) = match what {
            BesideRecovery::Finished => (
                BesideEventKind::InterruptedFinished,
                "An installation beside your emulator that was interrupted has been finished."
                    .to_string(),
            ),
            BesideRecovery::RolledBack => (
                BesideEventKind::InterruptedRemoved,
                "An installation beside your emulator that was interrupted has been removed. Nothing of yours was changed."
                    .to_string(),
            ),
            BesideRecovery::UndoFinished => (
                BesideEventKind::InterruptedUndoFinished,
                "An undo that was interrupted has been finished.".to_string(),
            ),
            BesideRecovery::NeedsAttention(why) => (
                BesideEventKind::LeftAsItWas,
                format!("EmuWiz left {name} as it is: {why}."),
            ),
        };
        if kind == BesideEventKind::LeftAsItWas
            && read_beside_events(data_root).is_ok_and(|events| {
                events
                    .iter()
                    .find(|e| e.emulator_id == *emulator_id && e.kind == kind)
                    .is_some_and(|e| e.sentence == sentence)
            })
        {
            continue;
        }
        let event = BesideEvent {
            at_unix: now(),
            emulator_id: emulator_id.clone(),
            version: None,
            kind,
            sentence,
        };
        if record_beside_event(data_root, &event).is_ok() {
            written += 1;
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap().join("data");
        fs::create_dir(&root).unwrap();
        (dir, root)
    }

    fn event(kind: BesideEventKind, sentence: &str) -> BesideEvent {
        BesideEvent {
            at_unix: 1,
            emulator_id: "ppsspp".into(),
            version: Some("2.0".into()),
            kind,
            sentence: sentence.into(),
        }
    }

    #[test]
    fn an_event_is_written_and_read_back_newest_first_in_a_private_file() {
        let (_d, root) = root();
        assert!(read_beside_events(&root).unwrap().is_empty());
        record_beside_event(&root, &event(BesideEventKind::Installed, "one")).unwrap();
        record_beside_event(&root, &event(BesideEventKind::Undone, "two")).unwrap();
        let read = read_beside_events(&root).unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!(read[0].sentence, "two");
        assert_eq!(read[1].kind, BesideEventKind::Installed);
        let mode = fs::metadata(root.join("emulators").join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_damaged_line_is_skipped() {
        let (_d, root) = root();
        record_beside_event(&root, &event(BesideEventKind::Installed, "one")).unwrap();
        let path = root.join("emulators").join(FILE);
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("{ not json\n");
        fs::write(&path, text).unwrap();
        record_beside_event(&root, &event(BesideEventKind::Undone, "two")).unwrap();
        let read = read_beside_events(&root).unwrap();
        assert_eq!(read.len(), 2);
    }

    #[test]
    fn a_link_in_place_of_the_file_is_refused_and_nothing_is_written_through_it() {
        let (d, root) = root();
        fs::create_dir(root.join("emulators")).unwrap();
        let target = d.path().join("elsewhere.txt");
        fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, root.join("emulators").join(FILE)).unwrap();
        assert!(record_beside_event(&root, &event(BesideEventKind::Installed, "x")).is_err());
        assert!(read_beside_events(&root).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }

    #[test]
    fn only_the_newest_five_hundred_are_kept() {
        let (_d, root) = root();
        for n in 0..(KEEP + 7) {
            record_beside_event(&root, &event(BesideEventKind::Installed, &format!("e{n}")))
                .unwrap();
        }
        let read = read_beside_events(&root).unwrap();
        assert_eq!(read.len(), KEEP);
        assert_eq!(read[0].sentence, format!("e{}", KEEP + 6));
        assert_eq!(read[KEEP - 1].sentence, "e7");
    }

    #[test]
    fn a_cancel_is_recorded_as_a_cancel_and_not_as_a_failure() {
        let cancelled = install_event("ppsspp", None, false, true, "c".into());
        let failed = install_event("ppsspp", None, false, false, "f".into());
        let done = install_event("ppsspp", Some("2.0".into()), true, false, "d".into());
        assert_eq!(cancelled.kind, BesideEventKind::InstallCancelled);
        assert_eq!(failed.kind, BesideEventKind::InstallFailed);
        assert_eq!(done.kind, BesideEventKind::Installed);
        assert_eq!(
            undo_event("ppsspp", None, false, "u".into()).kind,
            BesideEventKind::UndoFailed
        );
        assert_eq!(
            undo_event("ppsspp", None, true, "u".into()).kind,
            BesideEventKind::Undone
        );
    }

    #[test]
    fn what_the_recovery_did_is_recorded_once_even_when_it_is_found_again() {
        let (_d, root) = root();
        let found = vec![
            (
                "ppsspp".to_string(),
                "a".to_string(),
                BesideRecovery::Finished,
            ),
            (
                "cemu".to_string(),
                ".beside-x.json".to_string(),
                BesideRecovery::NeedsAttention("the record cannot be read".into()),
            ),
        ];
        assert_eq!(record_recovery(&root, &found), 2);
        // The same "left as it was" found again on the next page opening is
        // not written again.
        let again = vec![found[1].clone()];
        assert_eq!(record_recovery(&root, &again), 0);
        let read = read_beside_events(&root).unwrap();
        assert_eq!(read.len(), 2);
        assert!(read.iter().any(|e| e.kind == BesideEventKind::LeftAsItWas));
        assert!(
            read.iter()
                .any(|e| e.kind == BesideEventKind::InterruptedFinished)
        );
    }
}
