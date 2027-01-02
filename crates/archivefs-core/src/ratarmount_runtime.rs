//! Which Ratarmount EmuWiz mounts an archive with.
//!
//! Python 3.12.0 to 3.12.8, 3.13.0 and 3.13.1 move to the wrong place in a
//! file stored uncompressed in a ZIP when another file of the same ZIP was
//! read in between (python/cpython issue 127847). A Ratarmount that runs on
//! one of them can hand out wrong bytes for such a ZIP, a disc with several
//! tracks for example, without any error. Every other archive is read right.
//!
//! So a program is judged by what its Python does with such a ZIP, tried once
//! in memory, or else by the version it says it runs on; never by where it
//! is. The person may name a corrected one ([`SETTING`]); it is used for every
//! archive. A ZIP that is exposed to the fault is not mounted without a word
//! by a program known to have it: then it is said why, and what helps.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::dat::archive::limits::ArchiveLimits;
use crate::dat::archive::zip_preflight::preflight_zip;

/// The optional setting: a file of one line beside `config.toml`, the path of
/// the corrected program. Not in `config.toml`, which earlier EmuWiz versions
/// write anew without the lines they do not know.
pub const SETTING: &str = "ratarmount_corrected_program.txt";

/// An AppImage unpacks itself on its first start.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
const ANSWER_LIMIT: u64 = 64 * 1024;

type Python = (u32, u32, u32);

/// What is known about a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Judged {
    faulty: bool,
    python: Option<Python>,
}

impl Judged {
    fn named(self) -> String {
        self.python
            .map_or_else(String::new, |(a, b, c)| format!(" (Python {a}.{b}.{c})"))
    }
}

/// The fault itself, on a small ZIP in memory: an uncompressed file, another
/// one read in between, a step forward.
const TRIAL: &str = r#"
import io, zipfile
d = bytes(i % 251 for i in range(100000)); b = io.BytesIO()
with zipfile.ZipFile(b, "w") as z:
    z.writestr("a", d); z.writestr("b", d[::-1])
z = zipfile.ZipFile(b); f = z.open("a"); g = z.open("b")
f.read(10); g.read(9000); f.seek(50000)
print("reads right" if f.read(99) == d[50000:50099] else "reads wrong")
"#;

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
    choose_with(configured, corrected, own, &|| exposed(archive), &judge)
}

fn choose_with(
    configured: &str,
    corrected: Option<&str>,
    own: Option<&str>,
    exposed: &dyn Fn() -> bool,
    judge: &dyn Fn(&str) -> Option<Judged>,
) -> Result<String, String> {
    let right = |program: &&str| judge(program).is_some_and(|judged| !judged.faulty);
    if let Some(program) = corrected.filter(right) {
        return Ok(program.to_string());
    }
    if !exposed() {
        return Ok(configured.to_string());
    }
    let Some(judged) = judge(configured).filter(|judged| judged.faulty) else {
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
        "this ZIP holds several files, some stored without compression, and the Ratarmount in use{} can give wrong data for those without saying so.{named} A Ratarmount that runs on Python 3.12.9, 3.13.2 or newer reads it correctly: update yours, or put the path of one in {SETTING}, in the folder of EmuWiz's config.toml",
        judged.named()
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

/// What `program` does; found out once for as long as it is the same file.
/// `None` when neither its Python nor its version can be asked.
fn judge(program: &str) -> Option<Judged> {
    type Key = (PathBuf, u64, Option<SystemTime>);
    static KNOWN: OnceLock<Mutex<HashMap<Key, Judged>>> = OnceLock::new();
    let path = found(program)?;
    let metadata = path.metadata().ok()?;
    let key = (path.clone(), metadata.len(), metadata.modified().ok());
    let known = KNOWN.get_or_init(Default::default);
    if let Some(judged) = known.lock().ok().and_then(|known| known.get(&key).copied()) {
        return Some(judged);
    }
    let python = answer(Command::new(&path).arg("--version"))
        .as_deref()
        .and_then(python_said);
    let tried = its_python(&path)
        .and_then(|mut python| answer(python.arg("-c").arg(TRIAL)))
        .and_then(|said| match said.trim() {
            "reads right" => Some(false),
            "reads wrong" => Some(true),
            _ => None,
        });
    // No answer may be a slow moment: not remembered.
    let judged = Judged {
        faulty: tried.or_else(|| python.map(has_the_fault))?,
        python,
    };
    if let Ok(mut known) = known.lock() {
        known.insert(key, judged);
    }
    Some(judged)
}

/// The Python a script names in its first line. `None` for any other program
/// (an AppImage, a wrapper).
fn its_python(program: &Path) -> Option<Command> {
    let mut start = [0_u8; 512];
    let mut file = std::fs::File::open(program).ok()?;
    let read = file.read(&mut start).ok()?;
    let line = std::str::from_utf8(start[..read].split(|byte| *byte == b'\n').next()?).ok()?;
    let mut words = line.strip_prefix("#!")?.split_whitespace();
    let runs = words.next()?;
    let rest: Vec<&str> = words.collect();
    let python = |path: &str| {
        path.rsplit('/')
            .next()
            .unwrap_or_default()
            .starts_with("python")
    };
    if !python(runs) && !(runs.ends_with("/env") && rest.first().is_some_and(|name| python(name))) {
        return None;
    }
    let mut command = Command::new(runs);
    command.args(rest);
    Some(command)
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

/// What `command` prints, started as a mount is started.
fn answer(command: &mut Command) -> Option<String> {
    let mut child = command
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

/// The corrected program the person named (see [`SETTING`]), if they did.
pub(crate) fn corrected_named() -> Option<String> {
    let path = crate::app_dirs::config_path(SETTING).ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    let program = text.lines().next().unwrap_or_default().trim();
    (!program.is_empty()).then(|| program.to_string())
}

/// One line for the setup check: what the named corrected program is.
pub(crate) fn about_corrected(program: &str) -> Result<String, String> {
    match judge(program) {
        Some(judged) if judged.faulty => Err(format!(
            "{SETTING} names {program}{}, which has the same ZIP fault; it is not used",
            judged.named()
        )),
        Some(judged) => Ok(format!("{program} is used for archives{}", judged.named())),
        None => Err(format!(
            "{SETTING} names {program}, which was not found or cannot be tried; it is not used"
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
        let judge = |program: &str| {
            let (faulty, python) = match program {
                "old" | "old-too" => (true, (3, 12, 3)),
                "new" => (false, (3, 14, 8)),
                _ => return None,
            };
            Some(Judged {
                faulty,
                python: Some(python),
            })
        };
        let choose = |configured: &str, corrected: Option<&str>, own: Option<&str>, exposed| {
            choose_with(configured, corrected, own, &|| exposed, &judge)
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
        let old = Judged {
            faulty: true,
            python: Some((3, 12, 3)),
        };
        assert_eq!(judge(name), Some(old));
        assert_eq!(judge(name), Some(old));
        assert_eq!(std::fs::read_to_string(&asked).unwrap().lines().count(), 1);
        write("3.14.10");
        assert!(!judge(name).unwrap().faulty);
        assert!(about_corrected(name).unwrap().contains("3.14.10"));
        assert!(about_corrected("/nowhere/ratarmount").is_err());
    }
    /// What its Python does decides, whatever number it gives: a distribution
    /// may have corrected an old one.
    #[test]
    fn what_a_program_does_counts_before_the_version_it_gives() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let python = dir.path().join("python3-made-up");
        let program = dir.path().join("ratarmount");
        for (does, faulty) in [("right", false), ("wrong", true)] {
            // Given "-c" it answers the trial, else its version.
            let text = format!(
                "#!/bin/sh\n[ \"$1\" = -c ] && echo 'reads {does}' || echo 'cpython 3.12.3'\n"
            );
            std::fs::write(&python, text).unwrap();
            std::fs::write(&program, format!("#!{}\n# {does}\n", python.display())).unwrap();
            for file in [&python, &program] {
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let Some(mut command) = its_python(&program) else {
                panic!("a script names its Python");
            };
            let said = answer(command.arg("-c").arg(TRIAL)).unwrap();
            assert_eq!(said.trim(), format!("reads {does}"));
            assert_eq!(said.contains("wrong"), faulty);
        }
        let wrapper = dir.path().join("wrapper");
        std::fs::write(&wrapper, "#!/bin/sh\nexec true\n").unwrap();
        assert!(its_python(&wrapper).is_none());
        // The trial itself, where there is a Python: its number says which.
        let Some(number) = answer(Command::new("python3").args([
            "-c",
            "import sys; print('cpython %d.%d.%d' % sys.version_info[:3])",
        ])) else {
            return;
        };
        let said = answer(Command::new("python3").args(["-c", TRIAL])).unwrap();
        if !has_the_fault(python_said(&number).unwrap()) {
            assert_eq!(said.trim(), "reads right");
        }
    }
}
