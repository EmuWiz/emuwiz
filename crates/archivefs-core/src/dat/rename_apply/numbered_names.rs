//! Which name a game gets when the wanted one is taken: the wanted name, a
//! numbered one ("Game (1).nes"), or a named conflict. Read only: it lists the
//! folder and decides; the move itself reserves the name with
//! `renameat2(RENAME_NOREPLACE)`, so a name taken in between ends in a
//! refusal and never an overwrite. A clash does not make two files duplicates.

use std::collections::BTreeSet;
use std::path::Path;

use super::preflight::{ConflictKind, ContentKnowledge, NameConflict, folder_ignores_case};

/// What the person chose for a name that is taken by a different file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NamePolicy {
    /// Refuse that game and name both files (the default).
    #[default]
    Ask,
    /// Keep both: the new file gets "(n)" before its extension.
    KeepBoth,
}

/// The answer for one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The wanted name is free (or only the capitals of the game's own name
    /// change: the same file).
    Free,
    /// The game already carries the number EmuWiz gave it for this name.
    AlreadyNumbered,
    /// Keep both: this file name, number `n`; `beside` is the file that kept
    /// the wanted name.
    Numbered {
        name: String,
        n: u32,
        beside: std::path::PathBuf,
    },
    /// Refused for this game alone.
    Conflict(NameConflict),
}

/// How many numbers are tried before it is a refusal.
const MOST_NUMBERS: u32 = 999;

/// Decides the name of one game. `own` is the game's present file name;
/// `claimed` the names other games of this run have already been given in
/// this folder (the caller adds the result). `recorded_wanted` is the name
/// EmuWiz recorded when it numbered `own` (from its journal or the library);
/// a number is never taken from a name by its look alone.
#[must_use]
pub fn resolve(
    folder: &Path,
    own: &str,
    wanted: &str,
    policy: NamePolicy,
    recorded_wanted: Option<&str>,
    claimed: &BTreeSet<String>,
) -> Resolution {
    let names = list_names(folder);
    let insensitive = folder_ignores_case(folder);
    let reserve = || can_reserve_without_replacing(folder);
    decide(
        folder,
        &names,
        insensitive,
        &reserve,
        own,
        wanted,
        policy,
        recorded_wanted,
        claimed,
    )
}

fn list_names(folder: &Path) -> Vec<String> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

/// One game to give a name, for [`resolve_batch`].
#[derive(Debug, Clone)]
pub struct BatchRow {
    pub folder: std::path::PathBuf,
    pub own: String,
    pub wanted: String,
    pub recorded_wanted: Option<String>,
}

/// Decides every row of one preview: each folder is listed once, its case rule
/// and its reserve support asked once, and the names given to earlier rows
/// count as taken for later ones, so two games never get one number. Other
/// games' present names count as taken (games that trade names are planned
/// apart, as rings). Returns `(row index, answer)` in row order. Call it from
/// a worker: it reads folders.
#[must_use]
pub fn resolve_batch(rows: &[BatchRow], policy: NamePolicy) -> Vec<(usize, Resolution)> {
    use std::collections::BTreeMap;
    struct Folder {
        names: Vec<String>,
        insensitive: bool,
        reserve: Option<bool>,
        claimed: BTreeSet<String>,
    }
    let mut folders: BTreeMap<std::path::PathBuf, Folder> = BTreeMap::new();
    let mut out = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let state = folders.entry(row.folder.clone()).or_insert_with(|| Folder {
            names: list_names(&row.folder),
            insensitive: folder_ignores_case(&row.folder),
            reserve: None,
            claimed: BTreeSet::new(),
        });
        let reserve_known = state.reserve;
        let probed = std::cell::Cell::new(reserve_known);
        let reserve = || match probed.get() {
            Some(known) => known,
            None => {
                let found = can_reserve_without_replacing(&row.folder);
                probed.set(Some(found));
                found
            }
        };
        let answer = decide(
            &row.folder,
            &state.names,
            state.insensitive,
            &reserve,
            &row.own,
            &row.wanted,
            policy,
            row.recorded_wanted.as_deref(),
            &state.claimed,
        );
        state.reserve = probed.get();
        match &answer {
            Resolution::Free => {
                state.claimed.insert(row.wanted.clone());
            }
            Resolution::Numbered { name, .. } => {
                state.claimed.insert(name.clone());
            }
            Resolution::AlreadyNumbered | Resolution::Conflict(_) => {}
        }
        out.push((index, answer));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn decide(
    folder: &Path,
    names: &[String],
    insensitive: bool,
    can_reserve: &dyn Fn() -> bool,
    own: &str,
    wanted: &str,
    policy: NamePolicy,
    recorded_wanted: Option<&str>,
    claimed: &BTreeSet<String>,
) -> Resolution {
    let fold = |name: &str| {
        if insensitive {
            name.to_lowercase()
        } else {
            name.to_string()
        }
    };
    // Names in the folder other than the game itself.
    let mut taken: BTreeSet<String> = names
        .iter()
        .filter(|name| name.as_str() != own)
        .map(|name| fold(name))
        .collect();
    taken.extend(claimed.iter().map(|name| fold(name)));
    if recorded_wanted == Some(wanted) && numbered_form_of(own, wanted) {
        return Resolution::AlreadyNumbered;
    }
    let free = |name: &str| !taken.contains(&fold(name));
    if free(wanted) {
        return Resolution::Free;
    }
    let existing = folder.join(
        names
            .iter()
            .find(|name| name.as_str() != own && fold(name) == fold(wanted))
            .cloned()
            .unwrap_or_else(|| wanted.to_string()),
    );
    let exact = existing.file_name().is_some_and(|name| name == wanted);
    let kind = if exact || !insensitive {
        ConflictKind::DifferentFile
    } else {
        ConflictKind::DifferentFileCaseInsensitiveDrive
    };
    let conflict = |kind| {
        Resolution::Conflict(NameConflict {
            wanted: folder.join(wanted),
            existing: existing.clone(),
            kind,
            known: ContentKnowledge::NotCompared,
        })
    };
    if policy == NamePolicy::Ask {
        return conflict(kind);
    }
    if !can_reserve() {
        return conflict(ConflictKind::NumberNeededNotSupported);
    }
    let (stem, extension) = match wanted.rfind('.') {
        Some(dot) if dot > 0 => (&wanted[..dot], &wanted[dot..]),
        _ => (wanted, ""),
    };
    for n in 1..=MOST_NUMBERS {
        let name = format!("{stem} ({n}){extension}");
        if name == own {
            return Resolution::AlreadyNumbered;
        }
        if free(&name) {
            return Resolution::Numbered {
                name,
                n,
                beside: existing,
            };
        }
    }
    conflict(kind)
}

/// Whether `own` is `wanted` with a number before its extension.
fn numbered_form_of(own: &str, wanted: &str) -> bool {
    let (stem, extension) = match wanted.rfind('.') {
        Some(dot) if dot > 0 => (&wanted[..dot], &wanted[dot..]),
        _ => (wanted, ""),
    };
    own.strip_prefix(stem)
        .and_then(|rest| rest.strip_suffix(extension))
        .and_then(|rest| rest.strip_prefix(" ("))
        .and_then(|rest| rest.strip_suffix(')'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether a name can be reserved in `folder` without any chance of replacing
/// a file: `renameat2` with `RENAME_NOREPLACE` is supported there. Tried on
/// two scratch names that are created and removed by EmuWiz alone; a folder
/// that cannot be written, or answers EINVAL/ENOSYS, is "no".
fn can_reserve_without_replacing(folder: &Path) -> bool {
    #[cfg(test)]
    if let Some(forced) = FORCED_RESERVE.with(std::cell::Cell::get) {
        return forced;
    }
    use std::os::unix::ffi::OsStrExt;
    let pid = std::process::id();
    let from = folder.join(format!(".emuwiz-reserve-{pid}-a"));
    let to = folder.join(format!(".emuwiz-reserve-{pid}-b"));
    if std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&from)
        .is_err()
    {
        return false;
    }
    let (Ok(from_c), Ok(to_c)) = (
        std::ffi::CString::new(from.as_os_str().as_bytes()),
        std::ffi::CString::new(to.as_os_str().as_bytes()),
    ) else {
        let _ = std::fs::remove_file(&from);
        return false;
    };
    // SAFETY: both are valid NUL-terminated paths that live through the call.
    let worked = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } == 0;
    let _ = std::fs::remove_file(&from);
    let _ = std::fs::remove_file(&to);
    worked
}

#[cfg(test)]
thread_local! {
    static FORCED_RESERVE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::rename_apply::preflight::ForcedCase;

    fn folder_with(names: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in names {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        dir
    }

    #[test]
    fn a_free_name_is_free_and_a_taken_one_is_a_named_conflict_when_asking() {
        let dir = folder_with(&["Old.nes", "Game.nes"]);
        let none = BTreeSet::new();
        assert_eq!(
            resolve(
                dir.path(),
                "Old.nes",
                "New.nes",
                NamePolicy::Ask,
                None,
                &none
            ),
            Resolution::Free
        );
        let Resolution::Conflict(conflict) = resolve(
            dir.path(),
            "Old.nes",
            "Game.nes",
            NamePolicy::Ask,
            None,
            &none,
        ) else {
            panic!("expected a conflict");
        };
        assert_eq!(conflict.kind, ConflictKind::DifferentFile);
        assert_eq!(conflict.existing, dir.path().join("Game.nes"));
        assert!(dir.path().join("Game.nes").exists(), "nothing changed");
    }

    #[test]
    fn keep_both_takes_the_lowest_free_number_before_the_extension() {
        let dir = folder_with(&["Old.nes", "Game.nes", "Game (1).nes"]);
        let none = BTreeSet::new();
        let got = resolve(
            dir.path(),
            "Old.nes",
            "Game.nes",
            NamePolicy::KeepBoth,
            None,
            &none,
        );
        assert_eq!(
            got,
            Resolution::Numbered {
                name: "Game (2).nes".into(),
                n: 2,
                beside: dir.path().join("Game.nes"),
            }
        );
        // A name another game of the run already holds counts as taken.
        let claimed: BTreeSet<String> = ["Game (2).nes".to_string()].into();
        let Resolution::Numbered { name, .. } = resolve(
            dir.path(),
            "Old.nes",
            "Game.nes",
            NamePolicy::KeepBoth,
            None,
            &claimed,
        ) else {
            panic!()
        };
        assert_eq!(name, "Game (3).nes");
    }

    #[test]
    fn a_game_already_numbered_for_that_name_is_left_alone_and_never_numbered_again() {
        let dir = folder_with(&["Game.nes", "Game (1).nes"]);
        let none = BTreeSet::new();
        assert_eq!(
            resolve(
                dir.path(),
                "Game (1).nes",
                "Game.nes",
                NamePolicy::KeepBoth,
                Some("Game.nes"),
                &none
            ),
            Resolution::AlreadyNumbered
        );
        // Without EmuWiz's own record the look of a name decides nothing: a
        // game that is some other title is numbered past the "(1)" that exists.
        std::fs::write(dir.path().join("Other.nes"), "o").unwrap();
        let Resolution::Numbered { name, .. } = resolve(
            dir.path(),
            "Other.nes",
            "Game.nes",
            NamePolicy::KeepBoth,
            None,
            &none,
        ) else {
            panic!()
        };
        assert_eq!(name, "Game (2).nes");
        // The game that already has the number's name keeps it, record or not.
        assert_eq!(
            resolve(
                dir.path(),
                "Game (1).nes",
                "Game.nes",
                NamePolicy::KeepBoth,
                None,
                &none
            ),
            Resolution::AlreadyNumbered
        );
    }

    #[test]
    fn on_a_drive_that_ignores_case_a_second_file_is_a_conflict_naming_both() {
        let _insensitive = ForcedCase::insensitive();
        let dir = folder_with(&["Old.nes", "GAME.nes"]);
        let none = BTreeSet::new();
        let Resolution::Conflict(conflict) = resolve(
            dir.path(),
            "Old.nes",
            "Game.nes",
            NamePolicy::Ask,
            None,
            &none,
        ) else {
            panic!()
        };
        assert_eq!(
            conflict.kind,
            ConflictKind::DifferentFileCaseInsensitiveDrive
        );
        assert_eq!(conflict.existing, dir.path().join("GAME.nes"));
        // Keep both counts "GAME (1).nes" as the same name as "Game (1).nes".
        std::fs::write(dir.path().join("GAME (1).nes"), "x").unwrap();
        let Resolution::Numbered { name, .. } = resolve(
            dir.path(),
            "Old.nes",
            "Game.nes",
            NamePolicy::KeepBoth,
            None,
            &none,
        ) else {
            panic!()
        };
        assert_eq!(name, "Game (2).nes");
    }

    #[test]
    fn on_a_case_sensitive_drive_names_differing_by_case_are_two_files() {
        let dir = folder_with(&["Old.nes", "GAME.nes"]);
        if dir.path().join("game.nes").exists() {
            return; // the test drive ignores case
        }
        let none = BTreeSet::new();
        assert_eq!(
            resolve(
                dir.path(),
                "Old.nes",
                "Game.nes",
                NamePolicy::Ask,
                None,
                &none
            ),
            Resolution::Free
        );
    }

    #[test]
    fn keep_both_is_refused_where_a_name_cannot_be_reserved_safely() {
        let dir = folder_with(&["Old.nes", "Game.nes"]);
        FORCED_RESERVE.with(|forced| forced.set(Some(false)));
        let none = BTreeSet::new();
        let got = resolve(
            dir.path(),
            "Old.nes",
            "Game.nes",
            NamePolicy::KeepBoth,
            None,
            &none,
        );
        FORCED_RESERVE.with(|forced| forced.set(None));
        let Resolution::Conflict(conflict) = got else {
            panic!()
        };
        assert_eq!(conflict.kind, ConflictKind::NumberNeededNotSupported);
    }

    #[test]
    fn a_batch_lists_a_folder_once_and_never_gives_two_games_one_number() {
        let dir = folder_with(&["A.nes", "B.nes", "Game.nes"]);
        let row = |own: &str| BatchRow {
            folder: dir.path().to_path_buf(),
            own: own.into(),
            wanted: "Game.nes".into(),
            recorded_wanted: None,
        };
        let got = resolve_batch(&[row("A.nes"), row("B.nes")], NamePolicy::KeepBoth);
        let names: Vec<String> = got
            .iter()
            .map(|(_, answer)| match answer {
                Resolution::Numbered { name, .. } => name.clone(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(names, ["Game (1).nes", "Game (2).nes"]);
        let asked = resolve_batch(&[row("A.nes")], NamePolicy::Ask);
        assert!(matches!(asked[0].1, Resolution::Conflict(_)));
    }

    #[test]
    fn the_reserve_probe_leaves_no_file_behind_and_works_on_this_drive() {
        let dir = folder_with(&["Old.nes", "Game.nes"]);
        let none = BTreeSet::new();
        let got = resolve(
            dir.path(),
            "Old.nes",
            "Game.nes",
            NamePolicy::KeepBoth,
            None,
            &none,
        );
        assert!(matches!(got, Resolution::Numbered { .. }), "{got:?}");
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["Game.nes", "Old.nes"]);
    }
}
