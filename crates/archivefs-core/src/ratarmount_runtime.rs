//! Which Ratarmount EmuWiz mounts an archive with.
//!
//! Python 3.12.0 to 3.12.8, 3.13.0 and 3.13.1 move to the wrong place in a
//! file stored uncompressed in a ZIP when another file of the same ZIP was
//! read in between (python/cpython issue 127847). A Ratarmount that runs on
//! one of them can hand out wrong bytes for such a ZIP, a disc with several
//! tracks for example, without any error. Every other archive is read right.
//!
//! So a program is judged by the Python it says it runs on, never by where it
//! is. The person may name a corrected one in the configuration
//! ([`SETTING`]); it is used for every archive. A ZIP that is exposed to the
//! fault is never mounted with a program known to have it: then it is said
//! why, and what helps.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::dat::archive::limits::ArchiveLimits;
use crate::dat::archive::zip_preflight::preflight_zip;

/// The optional setting in `config.toml`, beside `ratarmount_bin`.
pub const SETTING: &str = "ratarmount_corrected_bin";

/// An AppImage unpacks itself on its first start.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
const ANSWER_LIMIT: u64 = 64 * 1024;

type Python = (u32, u32, u32);

fn has_the_fault(python: Python) -> bool {
    matches!(python, (3, 12, 0..=8) | (3, 13, 0..=1))
}

/// Chooses the program for `archive`: the corrected one the person named,
/// else the configured one, else (for an exposed ZIP) EmuWiz's own. An error
/// says in plain words why none of them may mount it.
pub(crate) fn choose(
    configured: &str,
    corrected: Option<&str>,
    own: Option<&str>,
    archive: &Path,
) -> Result<String, String> {
    choose_with(configured, corrected, own, &|| exposed(archive), &python_of)
}

fn choose_with(
    configured: &str,
    corrected: Option<&str>,
    own: Option<&str>,
    exposed: &dyn Fn() -> bool,
    python_of: &dyn Fn(&str) -> Option<Python>,
) -> Result<String, String> {
    let right = |program: &&str| python_of(program).is_some_and(|python| !has_the_fault(python));
    if let Some(program) = corrected.filter(right) {
        return Ok(program.to_string());
    }
    if !exposed() {
        return Ok(configured.to_string());
    }
    let Some(python) = python_of(configured).filter(|python| has_the_fault(*python)) else {
        return Ok(configured.to_string());
    };
    if let Some(program) = own.filter(right) {
        return Ok(program.to_string());
    }
    let named = match corrected {
        Some(program) => {
            format!(" {SETTING} names {program}, which was not found or has the same fault.")
        }
        None => String::new(),
    };
    Err(format!(
        "this ZIP holds several files, some stored without compression, and the Ratarmount in use (Python {}.{}.{}) can give wrong data for those without saying so.{named} A Ratarmount that runs on Python 3.12.9, 3.13.2 or newer reads it correctly: update yours, or name one as {SETTING} in EmuWiz's config.toml",
        python.0, python.1, python.2
    ))
}

/// Whether the fault can touch `archive`: a ZIP with a file stored
/// uncompressed and at least one other file. Reads only its list of files.
/// A ZIP whose list cannot be read is not mounted successfully either.
fn exposed(archive: &Path) -> bool {
    const ENCRYPTED: u16 = 1;
    let Ok(mut file) = std::fs::File::open(archive) else {
        return false;
    };
    let mut start = [0_u8; 2];
    if file.read_exact(&mut start).is_err() || &start != b"PK" {
        return false;
    }
    let Ok(len) = file.metadata().map(|metadata| metadata.len()) else {
        return false;
    };
    let Ok(list) = preflight_zip(
        &mut file,
        len,
        &ArchiveLimits::default(),
        &AtomicBool::new(false),
    ) else {
        // Too many files, or a kind this reader refuses: not known, so taken
        // as exposed.
        return true;
    };
    let files = || {
        list.entries
            .iter()
            .filter(|entry| !entry.is_directory && entry.logical_size > 0)
    };
    files().count() > 1 && files().any(|entry| entry.method == 0 && entry.flags & ENCRYPTED == 0)
}

fn found(program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.is_absolute() || path.components().count() > 1 {
        return path.is_file().then(|| path.to_path_buf());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|path| path.is_file())
}

/// The Python `program` runs on, from its own `--version`; asked once for as
/// long as the program is the same file. `None` when it does not say.
fn python_of(program: &str) -> Option<Python> {
    type Key = (PathBuf, u64, Option<SystemTime>);
    static KNOWN: OnceLock<Mutex<HashMap<Key, Python>>> = OnceLock::new();
    let path = found(program)?;
    let metadata = path.metadata().ok()?;
    let key = (path.clone(), metadata.len(), metadata.modified().ok());
    let known = KNOWN.get_or_init(Default::default);
    if let Some(python) = known.lock().ok().and_then(|known| known.get(&key).copied()) {
        return Some(python);
    }
    // No answer may be a slow moment: not remembered.
    let python = python_said(&version_text(&path)?)?;
    if let Ok(mut known) = known.lock() {
        known.insert(key, python);
    }
    Some(python)
}

/// "cpython 3.12.3" in what `--version` prints.
fn python_said(text: &str) -> Option<Python> {
    text.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        words.find(|word| word.eq_ignore_ascii_case("cpython"))?;
        let mut numbers = words
            .next()?
            .split('.')
            .map(|part| {
                part.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
            .map(|digits| digits.parse().ok());
        Some((numbers.next()??, numbers.next()??, numbers.next()??))
    })
}

/// Started as a mount is started, so that it is the same Python.
fn version_text(program: &Path) -> Option<String> {
    let mut child = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = out.take(ANSWER_LIMIT).read_to_end(&mut text);
        String::from_utf8_lossy(&text).into_owned()
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return reader.join().ok(),
            Ok(None) if started.elapsed() < ANSWER_WITHIN => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// The corrected program the configuration names, if it does.
pub(crate) fn corrected_in_config() -> Option<String> {
    let path = crate::default_config_path().ok()?;
    crate::corrected_ratarmount_from(&path)
}

/// One line for the setup check: what the named corrected program is.
pub(crate) fn about_corrected(program: &str) -> Result<String, String> {
    match python_of(program) {
        Some(python) if has_the_fault(python) => Err(format!(
            "{SETTING} names {program}, which runs on Python {}.{}.{} and has the same ZIP fault; it is not used",
            python.0, python.1, python.2
        )),
        Some((a, b, c)) => Ok(format!(
            "{program} is used for archives (Python {a}.{b}.{c})"
        )),
        None => Err(format!(
            "{SETTING} names {program}, which was not found or does not say which Python it runs on; it is not used"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    const INSTALLED: &str =
        "ratarmount 1.3.0\nSystem Software:\n    cpython 3.12.3\n    FUSE 3.14.0\n";

    #[test]
    fn a_program_is_judged_by_the_python_it_names() {
        assert_eq!(python_said(INSTALLED), Some((3, 12, 3)));
        assert_eq!(python_said("x\ncpython 3.14.8 (main)"), Some((3, 14, 8)));
        assert_eq!(python_said("CPython 3.13.0rc2"), Some((3, 13, 0)));
        assert_eq!(python_said("ratarmount 1.3.0"), None);
        for (python, faulty) in [
            ((3, 11, 9), false),
            ((3, 12, 0), true),
            ((3, 12, 8), true),
            ((3, 12, 9), false),
            ((3, 13, 1), true),
            ((3, 13, 2), false),
            ((3, 14, 0), false),
        ] {
            assert_eq!(has_the_fault(python), faulty, "{python:?}");
        }
    }

    #[test]
    fn an_exposed_zip_is_never_given_to_a_program_known_to_have_the_fault() {
        let python = |program: &str| match program {
            "old" | "old-too" => Some((3, 12, 3)),
            "new" => Some((3, 14, 8)),
            _ => None,
        };
        let choose = |configured: &str, corrected: Option<&str>, own: Option<&str>, exposed| {
            choose_with(configured, corrected, own, &|| exposed, &python)
        };
        let ok = |program: &str| Ok(program.to_string());
        // The corrected one is preferred for every archive.
        assert_eq!(choose("old", Some("new"), None, false), ok("new"));
        assert_eq!(choose("old", Some("new"), None, true), ok("new"));
        // Without one, everything goes on as before, but for the exposed ZIP.
        assert_eq!(choose("old", None, None, false), ok("old"));
        let why = choose("old", None, None, true).unwrap_err();
        assert!(why.contains("3.12.3") && why.contains(SETTING), "{why}");
        assert_eq!(choose("new", None, None, true), ok("new"));
        assert_eq!(choose("old", None, Some("new"), true), ok("new"));
        assert_eq!(choose("silent", None, None, true), ok("silent"));
        // A setting that helps nothing is said, never quietly passed over.
        for wrong in ["old-too", "gone"] {
            assert_eq!(choose("old", Some(wrong), None, false), ok("old"));
            let why = choose("old", Some(wrong), None, true).unwrap_err();
            assert!(why.contains(wrong), "{why}");
        }
    }

    #[test]
    fn only_a_zip_of_several_files_with_an_uncompressed_one_is_exposed() {
        use zip::CompressionMethod::{Deflated, Stored};
        let dir = tempfile::tempdir().unwrap();
        let made = |name: &str, files: &[(&str, zip::CompressionMethod)]| {
            let path = dir.path().join(name);
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for (name, method) in files {
                let options = zip::write::SimpleFileOptions::default().compression_method(*method);
                writer.start_file(*name, options).unwrap();
                writer.write_all(&[5; 300]).unwrap();
            }
            writer.finish().unwrap();
            path
        };
        assert!(exposed(&made(
            "disc.zip",
            &[("a.bin", Stored), ("b.bin", Stored)]
        )));
        assert!(exposed(&made(
            "mixed",
            &[("a.bin", Stored), ("b.cue", Deflated)]
        )));
        assert!(!exposed(&made("one.zip", &[("a.bin", Stored)])));
        assert!(!exposed(&made(
            "small.zip",
            &[("a", Deflated), ("b", Deflated)]
        )));
        let other = dir.path().join("game.7z");
        std::fs::write(&other, b"7z\xbc\xaf not a zip").unwrap();
        assert!(!exposed(&other));
    }

    /// A program is asked itself, and again when it was replaced.
    #[test]
    fn a_program_is_asked_once_and_again_after_it_was_replaced() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("any name");
        let asked = dir.path().join("asked");
        let write = |version: &str| {
            let text = format!(
                "#!/bin/sh\necho x >> '{}'\necho ratarmount\necho '  cpython {version}'\n",
                asked.display()
            );
            std::fs::write(&program, text).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let name = program.to_str().unwrap();
        write("3.12.3");
        assert_eq!(python_of(name), Some((3, 12, 3)));
        assert_eq!(python_of(name), Some((3, 12, 3)));
        assert_eq!(std::fs::read_to_string(&asked).unwrap().lines().count(), 1);
        write("3.14.10");
        assert_eq!(python_of(name), Some((3, 14, 10)));
        assert!(about_corrected(name).unwrap().contains("3.14.10"));
        assert!(about_corrected("/nowhere/ratarmount").is_err());
    }
}
