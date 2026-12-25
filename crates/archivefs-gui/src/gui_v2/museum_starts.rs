//! What happened the last time this exhibit was started on this computer.
//!
//! The exhibit's standing ("Researched and verified") is a statement about
//! the research: it was seen working once, on the machine it was made on.
//! Whether it starts here today is a different fact, and only a start on this
//! computer can say. It is kept beside the library (a few words per exhibit)
//! and shown next to the standing, never in place of it.
use archivefs_core::patch_manager::KnownDiscovery;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// What the last start of one exhibit did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StartedHere {
    /// Nobody has started it on this computer.
    NotTried,
    /// The session opened (the person then plays it).
    Opened { days_ago: u64, other_build: bool },
    /// It would not start, and why, in the words the person was shown.
    DidNotStart { why: String, days_ago: u64 },
}

impl StartedHere {
    /// The short answer for a card or the exhibit's page.
    pub(super) fn label(&self) -> String {
        match self {
            Self::NotTried => "Starts here: not tried yet".into(),
            Self::Opened {
                days_ago,
                other_build: true,
            } => format!("Starts here: yes, {}, with another build", when(*days_ago)),
            Self::Opened { days_ago, .. } => format!("Starts here: yes, {}", when(*days_ago)),
            Self::DidNotStart { days_ago, why, .. } if why.starts_with(OTHER_BUILD_FAILED) => {
                format!("Starts here: no, {}, with another build", when(*days_ago))
            }
            Self::DidNotStart { days_ago, .. } => {
                format!("Starts here: no, {}", when(*days_ago))
            }
        }
    }

    /// The reason, for the exhibit's own page.
    pub(super) fn reason(&self) -> Option<&str> {
        match self {
            Self::DidNotStart { why, .. } => Some(why),
            _ => None,
        }
    }

    pub(super) fn tone(&self) -> crate::ui::page_kit::Chip {
        use crate::ui::page_kit::Chip;
        match self {
            Self::NotTried => Chip::Neutral,
            Self::Opened { .. } => Chip::Good,
            Self::DidNotStart { .. } => Chip::Problem,
        }
    }
}

fn when(days_ago: u64) -> String {
    match days_ago {
        0 => "today".into(),
        1 => "yesterday".into(),
        n => format!("{n} days ago"),
    }
}

/// One entry as kept: seconds since the epoch, whether it opened, and why not.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    at: u64,
    opened: bool,
    why: String,
}

/// Kept in the reason field of a start (older notes read unchanged).
const OTHER_BUILD: &str = "with another build";
const OTHER_BUILD_FAILED: &str = "With another build: ";

static LAST: Mutex<Option<BTreeMap<String, Record>>> = Mutex::new(None);

fn file() -> Option<PathBuf> {
    archivefs_core::app_dirs::data_dir()
        .ok()
        .map(|data| data.join("museum-starts.tsv"))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// One line per exhibit: id, seconds, 1 or 0, the words (tabs and newlines
/// in the words are spaces). Anything that does not read is skipped.
fn read(text: &str) -> BTreeMap<String, Record> {
    text.lines()
        .filter_map(|line| {
            let mut part = line.splitn(4, '\t');
            let id = part.next()?.to_string();
            let at = part.next()?.parse().ok()?;
            let opened = part.next()? == "1";
            let why = part.next().unwrap_or("").to_string();
            (!id.is_empty()).then_some((id, Record { at, opened, why }))
        })
        .collect()
}

fn write(kept: &BTreeMap<String, Record>) -> String {
    kept.iter()
        .map(|(id, record)| {
            let why = record.why.replace(['\t', '\n', '\r'], " ");
            format!("{id}\t{}\t{}\t{why}\n", record.at, u8::from(record.opened))
        })
        .collect()
}

fn with_kept<T>(use_it: impl FnOnce(&mut BTreeMap<String, Record>) -> T) -> T {
    let mut held = LAST.lock().unwrap_or_else(|held| held.into_inner());
    let kept = held.get_or_insert_with(|| {
        file()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| read(&text))
            .unwrap_or_default()
    });
    use_it(kept)
}

/// Notes that `entry` opened (`None`) or did not start (`Some(why)`) just now.
pub(super) fn note(entry: &str, did_not_start: Option<&str>) {
    note_build(entry, did_not_start, false);
}

/// The same, saying the start used the core installed here and not the
/// build the exhibit was tested with. It is today's fact about this
/// computer; it never says the research was wrong.
pub(super) fn note_build(entry: &str, did_not_start: Option<&str>, other_build: bool) {
    let kept = with_kept(|kept| {
        kept.insert(
            entry.to_string(),
            Record {
                at: now(),
                opened: did_not_start.is_none(),
                why: match (did_not_start, other_build) {
                    (None, true) => OTHER_BUILD.to_string(),
                    (Some(why), true) => format!("{OTHER_BUILD_FAILED}{why}"),
                    (Some(why), false) => why.to_string(),
                    (None, false) => String::new(),
                },
            },
        );
        write(kept)
    });
    // Only a note: written whole beside the file, then renamed over it, on a
    // thread of its own. Failing to keep it never stops or delays an exhibit.
    if let Some(path) = file() {
        let _ = std::thread::Builder::new()
            .name("museum-starts".into())
            .spawn(move || {
                let Some(folder) = path.parent() else {
                    return;
                };
                let _ = std::fs::create_dir_all(folder);
                let part = path.with_extension("tsv.part");
                if std::fs::write(&part, kept).is_ok() {
                    let _ = std::fs::rename(&part, &path);
                }
            });
    }
}

/// What is known of `entry` on this computer.
pub(super) fn of(entry: &KnownDiscovery) -> StartedHere {
    with_kept(|kept| match kept.get(&entry.id) {
        None => StartedHere::NotTried,
        Some(record) => {
            let days_ago = now().saturating_sub(record.at) / 86_400;
            if record.opened {
                StartedHere::Opened {
                    days_ago,
                    other_build: record.why == OTHER_BUILD,
                }
            } else {
                StartedHere::DidNotStart {
                    why: record.why.clone(),
                    days_ago,
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_kept_reads_back_and_a_bad_line_is_skipped() {
        let mut kept = BTreeMap::new();
        kept.insert(
            "a-b".to_string(),
            Record {
                at: 5,
                opened: false,
                why: "Line one\nline\ttwo".into(),
            },
        );
        kept.insert(
            "c".to_string(),
            Record {
                at: 9,
                opened: true,
                why: String::new(),
            },
        );
        let text = write(&kept);
        let back = read(&format!("garbage\n{text}\t\t\n"));
        assert_eq!(back.len(), 2);
        assert_eq!(back["a-b"].why, "Line one line two");
        assert!(back["c"].opened);
        assert!(!back["a-b"].opened);
    }

    #[test]
    fn the_words_say_how_long_ago_and_never_claim_more_than_was_seen() {
        assert_eq!(StartedHere::NotTried.label(), "Starts here: not tried yet");
        assert_eq!(
            StartedHere::Opened {
                days_ago: 0,
                other_build: false
            }
            .label(),
            "Starts here: yes, today"
        );
        let failed = StartedHere::DidNotStart {
            why: "no core".into(),
            days_ago: 3,
        };
        assert_eq!(failed.label(), "Starts here: no, 3 days ago");
        assert_eq!(failed.reason(), Some("no core"));
        assert_eq!(StartedHere::NotTried.reason(), None);
        let other = StartedHere::Opened {
            days_ago: 0,
            other_build: true,
        };
        assert_eq!(other.label(), "Starts here: yes, today, with another build");
        let failed = StartedHere::DidNotStart {
            why: format!("{OTHER_BUILD_FAILED}it did not open"),
            days_ago: 0,
        };
        assert_eq!(failed.label(), "Starts here: no, today, with another build");
    }

    #[test]
    fn a_start_with_another_build_is_kept_as_that_and_reads_back() {
        let mut kept = BTreeMap::new();
        kept.insert(
            "a".to_string(),
            Record {
                at: 1,
                opened: true,
                why: OTHER_BUILD.into(),
            },
        );
        let back = read(&write(&kept));
        assert!(back["a"].opened && back["a"].why == OTHER_BUILD);
    }
}
