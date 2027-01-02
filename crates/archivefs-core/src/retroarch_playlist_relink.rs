//! Re-points RetroArch playlist, history and favourites entries at games that
//! EmuWiz moved. Only the JSON playlist format (RetroArch 1.7.6+: an object
//! with an `items` array) is rewritten, and only the `path` of items whose
//! game file (before any `#member` suffix) is one of the moved files. Every
//! other byte of meaning is kept: other fields, other items, order.
//!
//! Before a file changes, a copy is kept beside it
//! (`<name>.emuwiz-before-<unix>`, created exclusively, never overwritten) and
//! the new text replaces the file atomically. Legacy six-line playlists and
//! unreadable files are reported, never rewritten. Nothing is written while
//! RetroArch is running, because it rewrites its playlists on exit.
//! Saves need no change: RetroArch keys them by the content file name, which a
//! move never changes.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RelinkReport {
    /// Playlist files that were rewritten, with the backup kept for each.
    pub rewritten: Vec<(PathBuf, PathBuf)>,
    /// Items re-pointed across all files.
    pub items: usize,
    /// Files left untouched, with the reason.
    pub skipped: Vec<(PathBuf, String)>,
    /// Set when nothing was written because RetroArch is open.
    pub retroarch_running: bool,
    /// ES-DE artwork only: each renamed file's identity (device, inode,
    /// size), in the order of `rewritten`, so an Undo moves back only that
    /// same file.
    pub identities: Vec<(u64, u64, u64)>,
    /// ES-DE gamelists only: each entry moved to another system, by the
    /// game's new path, exactly as written there, so an Undo moves back only
    /// an entry nobody changed since.
    pub moved_entries: Vec<(PathBuf, String)>,
}

/// The playlist folders of the native and Flatpak installs under `home`.
/// Newer versions of RetroArch keep favourites and history in `builtin`.
pub fn playlist_dirs(home: &Path) -> Vec<PathBuf> {
    [
        ".config/retroarch/playlists",
        ".config/retroarch/playlists/builtin",
        ".config/retroarch",
        ".var/app/org.libretro.RetroArch/config/retroarch/playlists",
        ".var/app/org.libretro.RetroArch/config/retroarch/playlists/builtin",
        ".var/app/org.libretro.RetroArch/config/retroarch",
    ]
    .iter()
    .map(|relative| home.join(relative))
    .filter(|dir| dir.is_dir())
    .collect()
}

#[cfg(test)]
thread_local! {
    /// A test says RetroArch is open without starting one (this thread only).
    pub(crate) static PRETEND_RUNNING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a process named `retroarch` is running (read-only `/proc` scan).
pub fn retroarch_is_running() -> bool {
    #[cfg(test)]
    if PRETEND_RUNNING.with(std::cell::Cell::get) {
        return true;
    }
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_digit())
        })
        .any(|entry| {
            std::fs::read_to_string(entry.path().join("comm"))
                .is_ok_and(|comm| comm.trim().eq_ignore_ascii_case("retroarch"))
        })
}

/// Whether a running RetroArch has one of `games` loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetroArchHas {
    /// No RetroArch is running.
    NotRunning,
    /// A RetroArch names one of the games on its command line (or a
    /// `#member` of it), or holds it open.
    Loaded,
    /// RetroArch is running, but neither shows one of the games: it may have
    /// been loaded from RetroArch's own menu and closed after loading.
    CannotTell,
}

/// [`RetroArchHas`] for `games`, read from `/proc` (read-only).
pub fn retroarch_has_open(games: &[&std::path::Path]) -> RetroArchHas {
    retroarch_has_open_in(std::path::Path::new("/proc"), games)
}

/// [`retroarch_has_open`] with the process table at `proc_root` (tests).
pub fn retroarch_has_open_in(
    proc_root: &std::path::Path,
    games: &[&std::path::Path],
) -> RetroArchHas {
    let (running, open) = retroarch_open_paths_in(proc_root);
    retroarch_has_among(running, &open, games)
}

/// What every running RetroArch names on its command line or holds open,
/// read once from `/proc` (read-only); `false` when none runs. A batch reads
/// this once and asks [`retroarch_has_among`] for each game.
pub fn retroarch_open_paths() -> (bool, Vec<std::path::PathBuf>) {
    retroarch_open_paths_in(std::path::Path::new("/proc"))
}

/// [`retroarch_open_paths`] with the process table at `proc_root` (tests).
pub fn retroarch_open_paths_in(proc_root: &std::path::Path) -> (bool, Vec<std::path::PathBuf>) {
    use std::os::unix::ffi::OsStrExt;
    let mut running = false;
    let mut open = Vec::new();
    for entry in std::fs::read_dir(proc_root).into_iter().flatten().flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let process = entry.path();
        if !std::fs::read_to_string(process.join("comm"))
            .is_ok_and(|comm| comm.trim().eq_ignore_ascii_case("retroarch"))
        {
            continue;
        }
        running = true;
        let command_line = std::fs::read(process.join("cmdline")).unwrap_or_default();
        open.extend(
            command_line
                .split(|byte| *byte == 0)
                .filter(|argument| !argument.is_empty())
                .map(|argument| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(argument))),
        );
        open.extend(
            std::fs::read_dir(process.join("fd"))
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|fd| std::fs::read_link(fd.path()).ok()),
        );
    }
    (running, open)
}

/// [`RetroArchHas`] for `games` from what [`retroarch_open_paths`] read: a
/// path equal to a game, or a `#member` of it, means it is loaded.
pub fn retroarch_has_among(
    running: bool,
    open: &[std::path::PathBuf],
    games: &[&std::path::Path],
) -> RetroArchHas {
    use std::os::unix::ffi::OsStrExt;
    if !running {
        return RetroArchHas::NotRunning;
    }
    let names = |path: &std::path::Path| {
        games.iter().any(|game| {
            let game = game.as_os_str().as_bytes();
            let path = path.as_os_str().as_bytes();
            path == game
                || (path.len() > game.len() && path.starts_with(game) && path[game.len()] == b'#')
        })
    };
    if open.iter().any(|path| names(path)) {
        RetroArchHas::Loaded
    } else {
        RetroArchHas::CannotTell
    }
}

/// An item's game file and its `#member` suffix, if any.
fn item_file(path: &str) -> (&str, Option<&str>) {
    match path.split_once('#') {
        Some((file, member)) => (file, Some(member)),
        None => (path, None),
    }
}

/// The game an item's file belongs to: the file itself, or the game folder
/// it sits inside.
fn listed_game(file: &str, is_game: impl Fn(&Path) -> bool) -> Option<&Path> {
    Path::new(file)
        .ancestors()
        .find(|ancestor| is_game(ancestor))
}

/// Playlists bigger than this are not read for the preview.
const MAX_PLAYLIST_BYTES: u64 = 32 * 1024 * 1024;

/// Which of `games` each playlist in `dirs` lists, read only (the same files
/// and matching as [`relink_playlists`]). The result maps each listed game to
/// the playlists that name it. Legacy six-line playlists and unreadable files
/// are left out.
pub fn playlists_listing(
    dirs: &[PathBuf],
    games: &std::collections::BTreeSet<PathBuf>,
) -> BTreeMap<PathBuf, Vec<PathBuf>> {
    let mut listed: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    if games.is_empty() {
        return listed;
    }
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lpl")))
            .collect();
        files.sort();
        for file in files {
            let readable = std::fs::symlink_metadata(&file)
                .is_ok_and(|m| m.file_type().is_file() && m.len() <= MAX_PLAYLIST_BYTES);
            let Some(value) = readable
                .then(|| std::fs::read_to_string(&file).ok())
                .flatten()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            else {
                continue;
            };
            let Some(items) = value.get("items").and_then(Value::as_array) else {
                continue;
            };
            let mut named = std::collections::BTreeSet::new();
            for path in items.iter().filter_map(|item| item.get("path")?.as_str()) {
                if let Some(game) = listed_game(item_file(path).0, |game| games.contains(game)) {
                    named.insert(game.to_path_buf());
                }
            }
            for game in named {
                listed.entry(game).or_default().push(file.clone());
            }
        }
    }
    listed
}

/// Why an older (non-JSON) playlist is left as it is. RetroArch's own
/// documentation calls the six-line format deprecated; EmuWiz does not rewrite it.
pub const LEGACY_REASON: &str = "an older six-line (legacy) playlist, left exactly as it is";

/// Why a playlist whose bytes are not valid UTF-8 is left as it is. Only what
/// is known is said: part of the list is not readable text (in real lists, one
/// header field, `base_content_directory`, holds junk bytes while every game
/// line is valid text).
pub const NOT_UTF8_REASON: &str =
    "one part of this list is not readable text, so EmuWiz left it exactly as it is";

/// Whether `bytes` contain `needle` (an old game path), without decoding.
fn contains_bytes(bytes: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && bytes.windows(needle.len()).any(|window| window == needle)
}

/// Rewrites one playlist's text. `None` when nothing in it refers to a moved
/// game; `Err` when it is not a JSON playlist.
pub fn relink_text(
    text: &str,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Result<Option<(String, usize)>, String> {
    relink_text_with(text, moves, true)
}

/// [`relink_text`] that never touches a label: only the game paths change.
/// A playlist repair uses it, so every title stays as the person has it.
pub fn relink_paths_only(
    text: &str,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Result<Option<(String, usize)>, String> {
    relink_text_with(text, moves, false)
}

fn relink_text_with(
    text: &str,
    moves: &BTreeMap<PathBuf, PathBuf>,
    follow_labels: bool,
) -> Result<Option<(String, usize)>, String> {
    let mut value: Value = serde_json::from_str(text).map_err(|_| LEGACY_REASON.to_string())?;
    let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) else {
        return Err("JSON without an items list".into());
    };
    let mut changed = 0;
    let mut replaced: Vec<(String, String)> = Vec::new();
    let mut relabelled: Vec<(String, String)> = Vec::new();
    for item in items {
        let Some(path) = item.get("path").and_then(Value::as_str) else {
            continue;
        };
        let (file, member) = item_file(path);
        let moved = listed_game(file, |game| moves.contains_key(game)).and_then(|game| {
            let new = moves.get(game)?;
            let rest = Path::new(file).strip_prefix(game).ok()?;
            Some(if rest.as_os_str().is_empty() {
                new.clone()
            } else {
                new.join(rest)
            })
        });
        if let Some(new) = moved {
            let mut new_path = new.to_string_lossy().into_owned();
            // A member names a file inside an archive: it stays only while the
            // new file is an archive too (an archive re-pointed at the plain
            // file it held has no member any more).
            if let Some(member) = member
                && !(is_archive_name(file) && !is_archive_name(&new.to_string_lossy()))
            {
                new_path.push('#');
                new_path.push_str(member);
            }
            replaced.push((path.to_owned(), new_path.clone()));
            // The label follows the file name only while it is the title
            // RetroArch derived from the old name; a label the person edited
            // stays. The same rule runs backwards on Undo.
            if follow_labels
                && let Some(game) = listed_game(file, |game| moves.contains_key(game))
                && game == Path::new(file)
                && let Some(new_file) = moves.get(game)
                && let Some(label) = item.get("label").and_then(Value::as_str)
            {
                let (old_label, new_label) = (label_for(game), label_for(new_file));
                if label == old_label && old_label != new_label {
                    relabelled.push((old_label, new_label.clone()));
                    item["label"] = Value::String(new_label);
                }
            }
            item["path"] = Value::String(new_path);
            changed += 1;
        }
    }
    if changed == 0 {
        return Ok(None);
    }
    // Prefer changing only the path strings in the original text, so key
    // order, spacing and every other byte stay as RetroArch wrote them and an
    // Undo restores the file exactly. Used only when the edited text parses to
    // exactly the intended playlist; otherwise the playlist is re-serialised.
    if let Some(out) = replace_values_in_place(text, "path", &replaced)
        && let Some(out) = replace_values_in_place_if_any(&out, "label", &relabelled)
        && serde_json::from_str::<Value>(&out).ok().as_ref() == Some(&value)
    {
        return Ok(Some((out, changed)));
    }
    let mut out = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
    out.push('\n');
    Ok(Some((out, changed)))
}

/// Whether a path names an archive RetroArch opens members of.
pub(crate) fn is_archive_name(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".zip", ".7z", ".rar"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// The label RetroArch gives a game: its file name without the extension.
fn label_for(game: &Path) -> String {
    crate::file_name_titles(game).0
}

/// [`replace_values_in_place`] when there is anything to replace.
fn replace_values_in_place_if_any(
    text: &str,
    key: &str,
    replaced: &[(String, String)],
) -> Option<String> {
    if replaced.is_empty() {
        Some(text.to_owned())
    } else {
        replace_values_in_place(text, key, replaced)
    }
}

/// `text` with each old `"<key>"` value replaced by its new one, leaving every
/// other byte alone. `None` when an old value is not written in the plain
/// form `serde_json` produces (the caller then re-serialises instead).
fn replace_values_in_place(text: &str, key: &str, replaced: &[(String, String)]) -> Option<String> {
    let key_literal = format!("\"{key}\"");
    let mut out = text.to_owned();
    let mut done: Vec<&str> = Vec::new();
    for (old, new) in replaced {
        if done.contains(&old.as_str()) {
            continue;
        }
        done.push(old);
        let old_literal = serde_json::to_string(old).ok()?;
        let new_literal = serde_json::to_string(new).ok()?;
        let mut result = String::with_capacity(out.len());
        let mut rest = out.as_str();
        let mut hits = 0;
        while let Some(at) = rest.find(&old_literal) {
            let before = &rest[..at];
            let is_path_value = before
                .trim_end()
                .strip_suffix(':')
                .is_some_and(|name| name.trim_end().ends_with(&key_literal));
            result.push_str(before);
            if is_path_value {
                result.push_str(&new_literal);
                hits += 1;
            } else {
                result.push_str(&old_literal);
            }
            rest = &rest[at + old_literal.len()..];
        }
        result.push_str(rest);
        if hits == 0 {
            return None;
        }
        out = result;
    }
    Some(out)
}

/// Re-points every playlist in `dirs` (non-recursive `*.lpl`, regular files
/// only) at the moved games.
pub fn relink_playlists(dirs: &[PathBuf], moves: &BTreeMap<PathBuf, PathBuf>) -> RelinkReport {
    relink_playlists_with(dirs, moves, retroarch_is_running())
}

pub fn relink_playlists_with(
    dirs: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
    running: bool,
) -> RelinkReport {
    let mut report = RelinkReport::default();
    if moves.is_empty() {
        return report;
    }
    if running {
        report.retroarch_running = true;
        return report;
    }
    let stamp = crate::dat::sources::now_unix();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lpl")))
            .collect();
        files.sort();
        for file in files {
            let regular = std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_file());
            if !regular {
                report.skipped.push((file, "not a regular file".into()));
                continue;
            }
            let bytes = match std::fs::read(&file) {
                Ok(bytes) => bytes,
                Err(error) => {
                    report
                        .skipped
                        .push((file, format!("could not be read: {error}")));
                    continue;
                }
            };
            let text = match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(not_text) => {
                    // Not text EmuWiz can read: never decoded loosely, never
                    // rewritten, so the original stays byte for byte. It is
                    // mentioned only when it names a game that moved (found
                    // by comparing bytes, so a list in another encoding is
                    // still judged); a list about other games is not news.
                    use std::os::unix::ffi::OsStrExt;
                    let bytes = not_text.into_bytes();
                    if moves
                        .keys()
                        .any(|old| contains_bytes(&bytes, old.as_os_str().as_bytes()))
                    {
                        report.skipped.push((file, NOT_UTF8_REASON.to_string()));
                    }
                    continue;
                }
            };
            match relink_text(&text, moves) {
                Ok(None) => {}
                Ok(Some((new_text, count))) => {
                    let name = file
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    // Never overwritten: a second change in the same second (an
                    // Undo straight after a rename) gets the next free name.
                    let mut backup = file.with_file_name(format!("{name}.emuwiz-before-{stamp}"));
                    let mut kept = Err(std::io::Error::other("no free backup name"));
                    for attempt in 0..100 {
                        if attempt > 0 {
                            backup = file
                                .with_file_name(format!("{name}.emuwiz-before-{stamp}-{attempt}"));
                        }
                        kept = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&backup)
                            .and_then(|mut out| {
                                use std::io::Write;
                                out.write_all(text.as_bytes())?;
                                out.sync_all()
                            });
                        match &kept {
                            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                            _ => break,
                        }
                    }
                    if let Err(error) = kept {
                        report
                            .skipped
                            .push((file, format!("could not keep a backup: {error}")));
                        continue;
                    }
                    match crate::atomic_write_text(&file, &new_text) {
                        Ok(()) => {
                            report.items += count;
                            report.rewritten.push((file, backup));
                        }
                        Err(error) => report
                            .skipped
                            .push((file, format!("not rewritten: {error}"))),
                    }
                }
                Err(reason) => {
                    // Only worth reporting when the file mentions a moved game.
                    if moves
                        .keys()
                        .any(|old| text.contains(&*old.to_string_lossy()))
                    {
                        report.skipped.push((file, reason));
                    }
                }
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moves() -> BTreeMap<PathBuf, PathBuf> {
        BTreeMap::from([(
            PathBuf::from("/games/snes/Game (USA).zip"),
            PathBuf::from("/games/nes/Game (USA).zip"),
        )])
    }

    /// Release finding F1 / backlog O2: following a move and then its Undo
    /// must give back the playlist byte for byte, whatever its key order.
    #[test]
    fn a_move_and_its_undo_restore_the_playlist_byte_for_byte() {
        let original = "{\n  \"version\": \"1.5\",\n  \"default_core_path\": \"\",\n  \"items\": [\n    {\n      \"path\": \"/games/snes/Game (USA).zip\",\n      \"label\": \"Game\",\n      \"core_path\": \"DETECT\",\n      \"crc32\": \"DETECT\",\n      \"db_name\": \"x.lpl\"\n    }\n  ]\n}";
        let (moved, n) = relink_text(original, &moves()).unwrap().unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            moved,
            original.replace("/games/snes/Game (USA).zip", "/games/nes/Game (USA).zip"),
            "only the path changes; key order and spacing stay"
        );
        let back: BTreeMap<PathBuf, PathBuf> = moves().into_iter().map(|(a, b)| (b, a)).collect();
        let (undone, _) = relink_text(&moved, &back).unwrap().unwrap();
        assert_eq!(undone, original);
    }

    /// A label that happens to equal the old path is not a path and stays.
    #[test]
    fn only_path_values_are_replaced_in_place() {
        let text = r#"{"items":[{"label":"/games/snes/Game (USA).zip","path":"/games/snes/Game (USA).zip"}]}"#;
        let (out, _) = relink_text(text, &moves()).unwrap().unwrap();
        assert_eq!(
            out,
            r#"{"items":[{"label":"/games/snes/Game (USA).zip","path":"/games/nes/Game (USA).zip"}]}"#
        );
    }

    #[test]
    fn json_items_are_repointed_with_archive_members_and_other_fields_kept() {
        let text = r#"{"version":"1.5","items":[
            {"path":"/games/snes/Game (USA).zip#Game (USA).unh","label":"Game","core_path":"DETECT","crc32":"00|crc","db_name":"x.lpl"},
            {"path":"/games/snes/Other.zip","label":"Other"}]}"#;
        let (out, n) = relink_text(text, &moves()).unwrap().unwrap();
        assert_eq!(n, 1);
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v["items"][0]["path"],
            "/games/nes/Game (USA).zip#Game (USA).unh"
        );
        assert_eq!(v["items"][0]["label"], "Game");
        assert_eq!(v["items"][0]["crc32"], "00|crc");
        assert_eq!(v["items"][1]["path"], "/games/snes/Other.zip");
        assert_eq!(v["version"], "1.5");
    }

    fn renames() -> BTreeMap<PathBuf, PathBuf> {
        BTreeMap::from([(
            PathBuf::from("/games/snes/zelda_FINAL v2.sfc"),
            PathBuf::from("/games/snes/Zelda (USA).sfc"),
        )])
    }

    /// A playlist label derived from the old file name follows a rename and
    /// comes back on Undo; a label the person edited is left alone.
    #[test]
    fn a_label_made_from_the_old_file_name_follows_a_rename_and_its_undo() {
        let original = "{\n  \"items\": [\n    {\n      \"path\": \"/games/snes/zelda_FINAL v2.sfc\",\n      \"label\": \"zelda_FINAL v2\"\n    }\n  ]\n}";
        let (renamed, n) = relink_text(original, &renames()).unwrap().unwrap();
        assert_eq!(n, 1);
        let v: Value = serde_json::from_str(&renamed).unwrap();
        assert_eq!(v["items"][0]["path"], "/games/snes/Zelda (USA).sfc");
        assert_eq!(v["items"][0]["label"], "Zelda (USA)");
        let back: BTreeMap<PathBuf, PathBuf> = renames().into_iter().map(|(a, b)| (b, a)).collect();
        let (undone, _) = relink_text(&renamed, &back).unwrap().unwrap();
        assert_eq!(undone, original, "Undo restores the playlist exactly");

        let edited = r#"{"items":[{"path":"/games/snes/zelda_FINAL v2.sfc","label":"My Zelda"}]}"#;
        let (kept, _) = relink_text(edited, &renames()).unwrap().unwrap();
        let v: Value = serde_json::from_str(&kept).unwrap();
        assert_eq!(v["items"][0]["label"], "My Zelda");
    }

    #[test]
    fn entries_inside_a_moved_game_folder_follow_it() {
        let moves = BTreeMap::from([(
            PathBuf::from("/games/mixed/Game [BLES1]"),
            PathBuf::from("/games/ps3/Game [BLES1]"),
        )]);
        let text = r#"{"items":[{"path":"/games/mixed/Game [BLES1]/PS3_GAME/USRDIR/EBOOT.BIN"},{"path":"/games/mixed/Game [BLES10]/x"}]}"#;
        let (out, n) = relink_text(text, &moves).unwrap().unwrap();
        assert_eq!(n, 1);
        assert!(out.contains("/games/ps3/Game [BLES1]/PS3_GAME/USRDIR/EBOOT.BIN"));
        assert!(out.contains("/games/mixed/Game [BLES10]/x"));
    }

    #[test]
    fn unrelated_playlists_are_untouched_and_legacy_format_is_refused() {
        assert!(
            relink_text(r#"{"items":[{"path":"/x.zip"}]}"#, &moves())
                .unwrap()
                .is_none()
        );
        assert!(relink_text("/games/snes/Game (USA).zip\nGame\nDETECT\n", &moves()).is_err());
    }

    #[test]
    fn a_second_change_in_the_same_second_keeps_its_own_backup() {
        let dir = tempfile::tempdir().unwrap();
        let lpl = dir.path().join("Nintendo - SNES.lpl");
        let original = r#"{"items":[{"path":"/games/snes/Game (USA).zip","label":"G"}]}"#;
        std::fs::write(&lpl, original).unwrap();
        let dirs = vec![dir.path().to_path_buf()];
        // Forward, then straight back (an Undo right after a rename): the
        // second backup never collides with the first.
        let forward = relink_playlists_with(&dirs, &moves(), false);
        let back: BTreeMap<PathBuf, PathBuf> =
            moves().into_iter().map(|(old, new)| (new, old)).collect();
        let reverse = relink_playlists_with(&dirs, &back, false);
        assert!(forward.skipped.is_empty() && reverse.skipped.is_empty());
        assert_eq!((forward.items, reverse.items), (1, 1));
        assert_ne!(forward.rewritten[0].1, reverse.rewritten[0].1);
        assert_eq!(
            std::fs::read_to_string(&forward.rewritten[0].1).unwrap(),
            original
        );
        assert!(
            std::fs::read_to_string(&lpl)
                .unwrap()
                .contains("/games/snes/Game (USA).zip")
        );
    }

    #[test]
    fn files_are_backed_up_then_replaced_and_nothing_is_written_while_running() {
        let dir = tempfile::tempdir().unwrap();
        let lpl = dir.path().join("Nintendo - SNES.lpl");
        let original = r#"{"items":[{"path":"/games/snes/Game (USA).zip","label":"G"}]}"#;
        std::fs::write(&lpl, original).unwrap();
        let legacy = dir.path().join("old.lpl");
        std::fs::write(&legacy, "/games/snes/Game (USA).zip\nG\n").unwrap();
        let dirs = vec![dir.path().to_path_buf()];

        let held = relink_playlists_with(&dirs, &moves(), true);
        assert!(held.retroarch_running);
        assert_eq!(std::fs::read_to_string(&lpl).unwrap(), original);

        let report = relink_playlists_with(&dirs, &moves(), false);
        assert_eq!(report.items, 1);
        let (file, backup) = &report.rewritten[0];
        assert_eq!(file, &lpl);
        assert_eq!(std::fs::read_to_string(backup).unwrap(), original);
        assert!(
            std::fs::read_to_string(&lpl)
                .unwrap()
                .contains("/games/nes/Game (USA).zip")
        );
        assert!(
            report
                .skipped
                .iter()
                .any(|(p, why)| p == &legacy && why.contains("legacy"))
        );
        assert_eq!(
            std::fs::read_to_string(&legacy).unwrap(),
            "/games/snes/Game (USA).zip\nG\n"
        );
    }

    /// Lists that are not valid UTF-8 (a file name or label in another text
    /// encoding, as RetroArch writes what the file system holds): left byte for
    /// byte, no backup made, said briefly and only when they name a moved game;
    /// the readable lists beside them are still followed.
    #[test]
    fn favourites_and_history_in_their_own_folder_follow_a_game_too() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(".config/retroarch/playlists/builtin");
        std::fs::create_dir_all(&folder).unwrap();
        let entry = r#"{"items":[{"path":"/games/snes/Game (USA).zip","label":"Mine"}]}"#;
        for name in ["content_favorites.lpl", "content_history.lpl"] {
            std::fs::write(folder.join(name), entry).unwrap();
        }
        let report = relink_playlists_with(&playlist_dirs(home.path()), &moves(), false);
        assert_eq!(report.rewritten.len(), 2);
        for name in ["content_favorites.lpl", "content_history.lpl"] {
            let text = std::fs::read_to_string(folder.join(name)).unwrap();
            assert!(text.contains("/games/nes/Game (USA).zip"), "{text}");
            assert!(text.contains("\"Mine\""), "{text}");
        }
    }

    #[test]
    fn a_playlist_that_is_not_valid_utf8_is_left_untouched_and_said_briefly() {
        let dir = tempfile::tempdir().unwrap();
        let readable = dir.path().join("Readable.lpl");
        std::fs::write(
            &readable,
            r#"{"items":[{"path":"/games/snes/Game (USA).zip","label":"G"}]}"#,
        )
        .unwrap();
        // JSON naming the moved game, plus a Latin-1 byte (0xE9) in a label.
        let mut json_latin1 =
            br#"{"items":[{"path":"/games/snes/Game (USA).zip","label":"Caf"#.to_vec();
        json_latin1.extend_from_slice(&[0xE9, b'"', b'}', b']', b'}']);
        let json_list = dir.path().join("Json latin1.lpl");
        std::fs::write(&json_list, &json_latin1).unwrap();
        // The older six-line shape in the same encoding, naming the game.
        let mut six_latin1 = b"/games/snes/Game (USA).zip\nCaf".to_vec();
        six_latin1.extend_from_slice(&[0xE9, b'\n']);
        let six_list = dir.path().join("Six latin1.lpl");
        std::fs::write(&six_list, &six_latin1).unwrap();
        // Not valid UTF-8 and naming only other games: not worth a word.
        let other_list = dir.path().join("Other latin1.lpl");
        std::fs::write(&other_list, [b'/', b'o', b'k', 0xFF, 0xFE, b'\n']).unwrap();

        let report = relink_playlists_with(&[dir.path().to_path_buf()], &moves(), false);
        assert_eq!(report.items, 1, "the readable list is still followed");
        assert_eq!(report.rewritten.len(), 1);
        for (list, original) in [
            (&json_list, json_latin1.as_slice()),
            (&six_list, six_latin1.as_slice()),
        ] {
            assert_eq!(std::fs::read(list).unwrap(), original, "byte for byte");
            assert!(
                report
                    .skipped
                    .iter()
                    .any(|(p, why)| p == list && why == NOT_UTF8_REASON),
                "{list:?} is said"
            );
        }
        assert!(
            !report.skipped.iter().any(|(p, _)| p == &other_list),
            "a list that names no moved game is not reported"
        );
        // No backup copy appears for a file EmuWiz did not change.
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("emuwiz-before"))
            .count();
        assert_eq!(backups, 1, "only the rewritten list has a backup");
    }

    /// The real shape: an ordinary JSON list whose only invalid bytes sit in
    /// the `base_content_directory` header, every game line valid. Left
    /// exactly as it is, said briefly, because it names a moved game.
    #[test]
    fn a_list_with_junk_only_in_its_header_field_is_left_exactly_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = b"{\n  \"version\": \"1.5\",\n  \"base_content_directory\": \"".to_vec();
        bytes.extend_from_slice(&[0xC3, 0x28, 0xA0, 0xA1, 0xFF, b'x']);
        bytes.extend_from_slice(
            b"\",\n  \"items\": [\n    {\"path\": \"/games/snes/Game (USA).zip\", \"label\": \"G\"}\n  ]\n}\n",
        );
        let list = dir.path().join("Made up system.lpl");
        std::fs::write(&list, &bytes).unwrap();
        let report = relink_playlists_with(&[dir.path().to_path_buf()], &moves(), false);
        assert_eq!(report.items, 0);
        assert!(report.rewritten.is_empty());
        assert_eq!(std::fs::read(&list).unwrap(), bytes, "byte for byte");
        assert_eq!(
            report.skipped,
            vec![(list.clone(), NOT_UTF8_REASON.to_string())]
        );
        assert!(!NOT_UTF8_REASON.contains("encoding"));
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("emuwiz-before"))
            .count();
        assert_eq!(backups, 0, "nothing was changed, so no backup");
    }

    #[test]
    fn external_listing_reads_which_playlists_name_each_game_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let favourites = dir.path().join("content_favorites.lpl");
        let text = r#"{"items":[{"path":"/games/snes/Game (USA).zip#Game (USA).sfc"},{"path":"/games/snes/Other.zip"}]}"#;
        std::fs::write(&favourites, text).unwrap();
        let history = dir.path().join("content_history.lpl");
        std::fs::write(
            &history,
            r#"{"items":[{"path":"/games/ps3/Game [BLES1]/PS3_GAME/USRDIR/EBOOT.BIN"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("old.lpl"),
            "/games/snes/Game (USA).zip\nG\n",
        )
        .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&favourites, dir.path().join("linked.lpl")).unwrap();
        let games = std::collections::BTreeSet::from([
            PathBuf::from("/games/snes/Game (USA).zip"),
            PathBuf::from("/games/ps3/Game [BLES1]"),
            PathBuf::from("/games/snes/Unlisted.zip"),
        ]);

        let listed = playlists_listing(&[dir.path().to_path_buf()], &games);

        assert_eq!(
            listed,
            BTreeMap::from([
                (PathBuf::from("/games/ps3/Game [BLES1]"), vec![history]),
                (
                    PathBuf::from("/games/snes/Game (USA).zip"),
                    vec![favourites.clone()]
                ),
            ])
        );
        assert_eq!(std::fs::read_to_string(&favourites).unwrap(), text);
        assert!(playlists_listing(&[dir.path().to_path_buf()], &Default::default()).is_empty());
    }

    /// O8: only the game RetroArch names on its command line (or a member of
    /// it) or holds open counts as loaded; RetroArch running with neither is
    /// "cannot tell"; another program naming the game is ignored.
    #[test]
    fn retroarch_has_a_game_loaded_only_when_it_names_or_holds_it() {
        let proc_root = tempfile::tempdir().unwrap();
        let games = tempfile::tempdir().unwrap();
        let game = games.path().join("Quest.cue");
        let other = games.path().join("Other.cue");
        std::fs::write(&game, b"x").unwrap();
        std::fs::write(&other, b"x").unwrap();
        let process = |pid: &str, comm: &str, args: &[&str], open: &[&std::path::Path]| {
            let dir = proc_root.path().join(pid);
            std::fs::create_dir_all(dir.join("fd")).unwrap();
            std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
            std::fs::write(dir.join("cmdline"), args.join("\0")).unwrap();
            for (n, path) in open.iter().enumerate() {
                std::os::unix::fs::symlink(path, dir.join("fd").join(n.to_string())).unwrap();
            }
        };
        let has = |paths: &[&std::path::Path]| retroarch_has_open_in(proc_root.path(), paths);
        assert_eq!(has(&[&game]), RetroArchHas::NotRunning);
        process("10", "mpv", &["mpv", &game.display().to_string()], &[]);
        assert_eq!(has(&[&game]), RetroArchHas::NotRunning, "not RetroArch");
        process(
            "11",
            "retroarch",
            &["retroarch", "-L", "core.so", &other.display().to_string()],
            &[],
        );
        assert_eq!(has(&[&game]), RetroArchHas::CannotTell, "another game");
        assert_eq!(has(&[&other]), RetroArchHas::Loaded);
        process(
            "12",
            "retroarch",
            &["retroarch", &format!("{}#Quest.bin", game.display())],
            &[],
        );
        assert_eq!(has(&[&game]), RetroArchHas::Loaded, "a member of the game");
        let held = tempfile::tempdir().unwrap();
        let only_open = held.path().join("Held.sfc");
        std::fs::write(&only_open, b"x").unwrap();
        process("13", "retroarch", &["retroarch"], &[&only_open]);
        assert_eq!(has(&[&only_open]), RetroArchHas::Loaded, "held open");
    }
}
