//! Plain words for a library change that could not be saved because the
//! library database stayed busy for the whole bounded wait.
//!
//! The database gives up after its busy wait and reports "database is
//! locked". That is true but says nothing a player can act on. Only the
//! wording is decided here: nothing is retried and no lock is looked at.
//! What keeps the library busy is not known at this point (another EmuWiz
//! window, or an earlier task held up by a drive that is not answering), so
//! neither is claimed. The one exception is a scan of this EmuWiz: it holds
//! the library from its start to its end, the window knows that it is
//! running, and [`plain_during_scan`] then names it.

/// What a failed save left behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Saved {
    /// The change is saved whole or not at all.
    Nothing,
    /// The work saves in several steps; steps before the failure stay.
    Earlier,
}

/// The first sentence for a busy library. The same words are used wherever
/// EmuWiz says this, so keep them in step.
const BUSY: &str = "EmuWiz is saving something else in your library right now.";
const ADVICE: &str = "Try again in a moment. If it keeps happening, close any other EmuWiz window; \
                      a drive that is not responding can also keep the library busy until it \
                      answers.";
const KEPT_EARLIER: &str = "What was saved before this stays; the rest was not saved.";
/// The first sentence while a scan of this EmuWiz keeps the library busy.
const SCANNING: &str = "EmuWiz is scanning your game folders and can't save this yet.";

/// Whether this error text is the database giving up on a busy library.
pub(crate) fn is_busy(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("database is locked") || lower.contains("database table is locked")
}

/// The plain message for a busy library, or `None` for any other error,
/// which keeps its own text.
pub(crate) fn plain(raw: &str, saved: Saved) -> Option<String> {
    is_busy(raw).then(|| {
        let kept = match saved {
            Saved::Nothing => "Nothing was changed, so your change was not saved.",
            Saved::Earlier => KEPT_EARLIER,
        };
        format!("{BUSY} {kept} {ADVICE}")
    })
}

/// The plain message for a library that is busy while a scan of this EmuWiz
/// is running, or `None` for any other error. The scan is what holds the
/// library then, so it is named, with the number of files it has looked at
/// so far, and what can be done about it: wait for it, or cancel it. Closing
/// other windows would not help, so that advice is not given.
pub(crate) fn plain_during_scan(raw: &str, saved: Saved, files_looked_at: u64) -> Option<String> {
    is_busy(raw).then(|| {
        let files = match files_looked_at {
            1 => "1 file".to_string(),
            files => format!("{} files", grouped(files)),
        };
        let scanning = format!(
            "{SCANNING} It will work when the scan finishes ({files} looked at so far); you can \
             also Cancel the scan."
        );
        match saved {
            Saved::Nothing => scanning,
            Saved::Earlier => format!("{scanning} {KEPT_EARLIER}"),
        }
    })
}

/// Whether `shown` is the message of [`plain_during_scan`]. It names a scan
/// of this EmuWiz and offers to cancel it, so it is only true while that scan
/// runs.
pub(crate) fn names_a_scan(shown: &str) -> bool {
    shown.starts_with(SCANNING)
}

/// 38421 -> "38,421".
fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The feedback for a failed action: the plain message with the error's
/// own words as its details when the library was busy, the error otherwise.
pub(crate) fn failed(raw: String, saved: Saved) -> crate::app::ActionFeedback {
    let plain = plain(&raw, saved);
    let (message, more_information) = match plain {
        Some(plain) => (plain, Some(raw)),
        None => (raw, None),
    };
    crate::app::ActionFeedback {
        succeeded: false,
        message,
        cleanup: None,
        warning: None,
        more_information,
    }
}

/// Heading and text of the Library page when the game list cannot be read
/// because another EmuWiz that is still running holds the library file.
/// Why that EmuWiz is taking long is not known here, so the drive is named
/// only as something that can be the reason.
pub(crate) const LOAD_HELD_HEADING: &str = "Another EmuWiz is still updating your library";
pub(crate) const LOAD_HELD: &str = "An EmuWiz that is still running on this computer is saving a library update, so the game list cannot be read yet. If you closed EmuWiz during a scan, it is finishing that scan in the background, and it waits for any drive that is not responding. If a drive was unplugged or switched off, reconnecting it lets the scan finish. When it has finished, press Retry. Your game files were not changed.";
/// The same page when the library is busy and who holds it is not known.
pub(crate) const LOAD_BUSY_HEADING: &str = "Your game library is busy";
const LOAD_BUSY: &str = "EmuWiz could not read its saved game list because the library is busy with another task. This does not mean you have no games. Your game files were not changed.";

/// The text under [`LOAD_BUSY_HEADING`].
pub(crate) fn load_busy() -> String {
    format!("{LOAD_BUSY} {ADVICE}")
}

/// In place of [`load_busy`] when it was a search that could not save what it
/// had found (`archivefs_core::says_scan_was_not_saved`): no reading failed.
pub(crate) const SEARCH_NOT_SAVED: &str = "The search could not save what it found because the library stayed busy. Nothing was changed. Search again.";

/// The process holding a write lock on the file with this device and
/// inode, read off the kernel's lock table (`/proc/locks`) given as
/// `locks`. A reader's shared lock is not a writer at work, and a process
/// waiting for a lock holds nothing, so neither is returned.
pub(crate) fn lock_holder(locks: &str, device: (u32, u32), inode: u64) -> Option<u32> {
    let file = format!("{:02x}:{:02x}:{inode}", device.0, device.1);
    locks.lines().find_map(|line| {
        let mut fields = line.split_whitespace().skip(1);
        if fields.next()? == "->" {
            return None;
        }
        let _advisory = fields.next()?;
        let writes = fields.next()? == "WRITE";
        let pid = fields.next()?;
        if writes && fields.next()? == file {
            pid.parse().ok()
        } else {
            None
        }
    })
}

/// Whether another running EmuWiz holds a lock on this library file. False
/// whenever that cannot be established. Reads the kernel's lock table and
/// one local file's facts; nothing is opened or waited for.
pub(crate) fn held_by_another_emuwiz(database: &std::path::Path) -> bool {
    write_lock_holder(database).is_some_and(is_another_emuwiz)
}

/// The process holding a write lock on this library file, read off the
/// kernel's lock table. `None` whenever that cannot be established.
pub(crate) fn write_lock_holder(database: &std::path::Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let facts = std::fs::metadata(database).ok()?;
    let device = (libc::major(facts.dev()), libc::minor(facts.dev()));
    let locks = std::fs::read_to_string("/proc/locks").ok()?;
    lock_holder(&locks, device, facts.ino())
}

/// Whether `pid` is another process running the same program as this one
/// (by its kernel process name). False for this process itself and for
/// anything that cannot be read.
pub(crate) fn is_another_emuwiz(pid: u32) -> bool {
    pid != std::process::id()
        && process_name(pid).is_some_and(|theirs| Some(theirs) == own_process_name())
}

/// The kernel's short name for a process (`/proc/<pid>/comm`), if readable.
pub(crate) fn process_name(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|name| name.trim_end().to_string())
}

fn own_process_name() -> Option<String> {
    std::fs::read_to_string("/proc/self/comm")
        .ok()
        .map(|name| name.trim_end().to_string())
}

/// Whether this text is already the plain message.
pub(crate) fn is_plain(message: &str) -> bool {
    message.starts_with(BUSY) || message.starts_with(SCANNING)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_holder_of_a_library_lock_is_read_off_the_lock_table() {
        let locks = "1: POSIX  ADVISORY  WRITE 3808146 fc:00:12751482 1073741824 1073742335\n\
                     2: FLOCK  ADVISORY  WRITE 77 fc:00:99 0 EOF\n\
                     3: POSIX  ADVISORY  READ 500 00:2f:7 0 EOF\n\
                     3: -> POSIX  ADVISORY  WRITE 501 00:2f:7 0 EOF\n";
        assert_eq!(lock_holder(locks, (0xfc, 0), 12_751_482), Some(3_808_146));
        // A reader's shared lock, or a process only waiting, is no writer.
        assert_eq!(lock_holder(locks, (0, 0x2f), 7), None);
        assert_eq!(lock_holder(locks, (0xfc, 0), 1), None);
        assert_eq!(lock_holder("", (0xfc, 0), 1), None);
    }

    #[test]
    fn a_reader_listed_before_the_writer_is_not_taken_for_the_writer() {
        let locks = "1: POSIX  ADVISORY  READ 500 fc:00:42 1073741826 1073742335\n\
                     2: POSIX  ADVISORY  WRITE 600 fc:00:42 1073741824 1073742335\n";
        assert_eq!(lock_holder(locks, (0xfc, 0), 42), Some(600));
        let readers = "1: POSIX  ADVISORY  READ 500 fc:00:42 1073741826 1073742335\n";
        assert_eq!(lock_holder(readers, (0xfc, 0), 42), None);
    }

    const RAW: &str = "database error: failed to add the game: database is locked";

    #[test]
    fn a_busy_library_is_said_plainly_for_a_change_saved_whole_or_not_at_all() {
        assert_eq!(
            plain(RAW, Saved::Nothing).as_deref(),
            Some(
                "EmuWiz is saving something else in your library right now. Nothing was \
                 changed, so your change was not saved. Try again in a moment. If it keeps \
                 happening, close any other EmuWiz window; a drive that is not responding can \
                 also keep the library busy until it answers."
            )
        );
    }

    #[test]
    fn a_save_refused_while_this_emuwiz_scans_names_the_scan_and_no_other_window() {
        let shown = plain_during_scan(RAW, Saved::Nothing, 38_421).unwrap();
        assert_eq!(
            shown,
            "EmuWiz is scanning your game folders and can't save this yet. It will work when \
             the scan finishes (38,421 files looked at so far); you can also Cancel the scan."
        );
        assert!(!shown.contains("close any other EmuWiz window"));
        assert!(!shown.contains("database is locked"));
        assert!(is_plain(&shown));
        // One file is "1 file", and a scan that has looked at none yet says so.
        assert!(
            plain_during_scan(RAW, Saved::Nothing, 1)
                .unwrap()
                .contains("(1 file looked at so far)")
        );
        assert!(
            plain_during_scan(RAW, Saved::Nothing, 0)
                .unwrap()
                .contains("(0 files looked at so far)")
        );
        // Work saved in steps still says what stayed.
        let stepped = plain_during_scan(RAW, Saved::Earlier, 7).unwrap();
        assert!(stepped.ends_with(
            "(7 files looked at so far); you can also Cancel the scan. What was saved before \
             this stays; the rest was not saved."
        ));
        assert!(!stepped.contains("close any other EmuWiz window"));
        assert!(is_plain(&stepped));
        // Any other error keeps its own text, scan or no scan.
        assert_eq!(
            plain_during_scan("database error: disk I/O error", Saved::Nothing, 7),
            None
        );
    }

    #[test]
    fn the_game_list_that_cannot_be_read_gives_the_same_advice() {
        let shown = load_busy();
        assert!(shown.starts_with("EmuWiz could not read its saved game list"));
        assert!(shown.ends_with(
            "Try again in a moment. If it keeps happening, close any other EmuWiz window; a \
             drive that is not responding can also keep the library busy until it answers."
        ));
    }

    #[test]
    fn a_busy_library_during_work_saved_in_steps_does_not_say_nothing_changed() {
        let shown = plain(
            "database error: failed to refresh source folder: database is locked",
            Saved::Earlier,
        )
        .unwrap();
        assert!(shown.contains("What was saved before this stays; the rest was not saved."));
        assert!(!shown.contains("Nothing was changed"));
        assert!(is_plain(&shown));
    }

    #[test]
    fn a_failed_action_keeps_the_errors_own_words_as_details_only_when_busy() {
        let busy = failed(RAW.to_string(), Saved::Nothing);
        assert!(!busy.succeeded);
        assert!(is_plain(&busy.message));
        assert!(busy.message.contains("Nothing was changed"));
        assert_eq!(busy.more_information.as_deref(), Some(RAW));

        let stepped = failed(RAW.to_string(), Saved::Earlier);
        assert!(stepped.message.contains("What was saved before this stays"));

        let other = failed(
            "database error: no platform alias matches 'x'".into(),
            Saved::Nothing,
        );
        assert_eq!(
            other.message,
            "database error: no platform alias matches 'x'"
        );
        assert_eq!(other.more_information, None);
    }

    #[test]
    fn a_locked_table_counts_as_busy() {
        assert!(is_busy(
            "database error: failed to save: database table is locked"
        ));
    }

    #[test]
    fn other_database_errors_keep_their_own_text() {
        for raw in [
            "database error: failed to read schema version: not a database",
            "database error: failed to add the game: UNIQUE constraint failed",
            "database error: disk I/O error",
            "scanner error: /games: Permission denied (os error 13)",
        ] {
            assert_eq!(plain(raw, Saved::Nothing), None, "{raw}");
            assert!(!is_plain(raw));
        }
    }
}
