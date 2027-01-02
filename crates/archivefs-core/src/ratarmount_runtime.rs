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
//! is. What was tried and what only follows from a version are kept apart. The
//! person may name a corrected one ([`SETTING`]); it is used for every archive
//! it can open. Otherwise one that is found on this computer is used for the
//! ZIPs the usual one could misread. A ZIP that is exposed to the fault is not mounted without a word
//! by a program known to have it: then it is said why, and what helps.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Judged {
    faulty: bool,
    /// Its Python read the trial ZIP here; else this follows from its version.
    tried: bool,
    python: Option<Python>,
}

impl Judged {
    fn named(self) -> String {
        self.python
            .map_or_else(String::new, |(a, b, c)| format!(" (Python {a}.{b}.{c})"))
    }

    /// What may be said about it: only a trial confirms anything.
    fn in_words(self) -> &'static str {
        match (self.faulty, self.tried) {
            (false, true) => "tried here: it reads ZIPs correctly",
            (false, false) => {
                "by its version it should read ZIPs correctly; that could not be tried here"
            }
            (true, true) => {
                "tried here: it can read a ZIP wrongly that holds several files stored without compression"
            }
            (true, false) => {
                "by its version it can read a ZIP wrongly that holds several files stored without compression"
            }
        }
    }
}

/// The fault itself, on a small ZIP in memory: an uncompressed file, another
/// one read in between, a step forward. Then the files the answer depends on:
/// the Python, its ZIP reader and the Ratarmount packages.
const TRIAL: &str = r#"
import io, zipfile
d = bytes(i % 251 for i in range(100000)); b = io.BytesIO()
with zipfile.ZipFile(b, "w") as z:
    z.writestr("a", d); z.writestr("b", d[::-1])
z = zipfile.ZipFile(b); f = z.open("a"); g = z.open("b")
f.read(10); g.read(9000); f.seek(50000)
print("reads right" if f.read(99) == d[50000:50099] else "reads wrong")
import sys
print(sys.executable); print(zipfile.__file__)
try:
    import importlib.util as u, importlib.metadata as m
    for n in ("ratarmount", "ratarmountcore"):
        s = u.find_spec(n)
        if s and s.origin: print(s.origin)
        try: print(m.distribution(n)._path / "METADATA")
        except Exception: pass
except Exception: pass
"#;

fn has_the_fault(python: Python) -> bool {
    matches!(python, (3, 12, 0..=8) | (3, 13, 0..=1))
}

/// Chooses the program for `archive`: the corrected one the person named,
/// else the configured one. For an exposed ZIP the first that was tried and
/// reads right, EmuWiz's own and others on this computer included, before one
/// that only should by its version. An error says in plain words why none of
/// them may mount it.
pub(crate) fn choose(
    configured: &str,
    corrected: Option<&str>,
    own: Option<&str>,
    archive: &Path,
) -> Result<String, String> {
    let others = || {
        own.map(str::to_string)
            .into_iter()
            .chain(on_this_computer())
            .collect()
    };
    choose_with(configured, corrected, &others, &|| exposed(archive), &judge)
}

fn choose_with(
    configured: &str,
    corrected: Option<&str>,
    others: &dyn Fn() -> Vec<String>,
    exposed: &dyn Fn() -> bool,
    judge: &dyn Fn(&str) -> Option<Judged>,
) -> Result<String, String> {
    if let Some(program) = corrected
        && judge(program).is_some_and(|judged| !judged.faulty && judged.tried)
    {
        return Ok(program.to_string());
    }
    if !exposed() {
        let usable =
            corrected.filter(|program| judge(program).is_some_and(|judged| !judged.faulty));
        return Ok(usable.unwrap_or(configured).to_string());
    }
    let usual = judge(configured);
    if usual.is_some_and(|judged| !judged.faulty && judged.tried) {
        return Ok(configured.to_string());
    }
    let others = others();
    let reads_right = |tried: bool| {
        corrected
            .into_iter()
            .chain([configured])
            .chain(others.iter().map(String::as_str))
            .find(|program| {
                judge(program).is_some_and(|judged| !judged.faulty && judged.tried == tried)
            })
    };
    if let Some(program) = reads_right(true).or_else(|| reads_right(false)) {
        return Ok(program.to_string());
    }
    let Some(judged) = usual else {
        return Ok(configured.to_string());
    };
    let named = match corrected {
        Some(program) => {
            format!(" The one chosen in Settings, {program}, was not found or has the same fault.")
        }
        None => String::new(),
    };
    Err(format!(
        "this ZIP holds several files, some stored without compression, and the Ratarmount in use{} can give wrong data for those without saying so.{named} A Ratarmount that runs on Python 3.12.9, 3.13.2 or newer reads it correctly: update yours, or choose one in Settings, under {SETTINGS_PLACE}",
        judged.named()
    ))
}

/// Every Ratarmount in the places programs are kept, the search path and the
/// usual `bin` folders, and those this computer's archive mounts run on. One
/// kept elsewhere is chosen in Settings.
fn on_this_computer() -> Vec<String> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    dirs.extend(["/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(Path::new(&home).join(".local/bin"));
    }
    let mut programs = ratarmounts_in(&dirs);
    for program in crate::dat::archive_mounts::running_ratarmounts() {
        if let Some(name) = program.to_str()
            && !programs.iter().any(|known| known == name)
        {
            programs.push(name.to_string());
        }
    }
    programs
}

fn ratarmounts_in(dirs: &[PathBuf]) -> Vec<String> {
    let mut programs: Vec<String> = Vec::new();
    for dir in dirs {
        let program = dir.join("ratarmount");
        if let Some(name) = program.to_str()
            && program.is_absolute()
            && program.is_file()
            && !programs.iter().any(|known| known == name)
        {
            programs.push(name.to_string());
        }
    }
    programs
}

/// Whether the fault can touch `archive`: a ZIP with a file stored
/// uncompressed and at least one other file. Reads only its list of files.
/// A ZIP whose list cannot be read is not mounted successfully either.
pub(crate) fn exposed(archive: &Path) -> bool {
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

/// Kept in EmuWiz's data folder, so that a program is tried again only once it
/// changed. Lost or damaged, it is made anew.
const FOUND_OUT: &str = "ratarmount_runtimes.json";

/// What was found out about each program, by its path.
type FoundOut = HashMap<String, Known>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Known {
    /// The program, its Python, that Python's ZIP reader and the Ratarmount
    /// packages, as they were when it was tried.
    files: Vec<FileThen>,
    judged: Judged,
    /// When a version was all there was to go by. What lies behind such a
    /// program is not known, so this is never saved and soon asked again.
    #[serde(skip)]
    by_version: Option<Instant>,
}

const VERSION_LASTS: Duration = Duration::from_secs(600);

/// The path asked for, the file it led to, and that file's size and time of
/// change in seconds and nanoseconds.
type FileThen = (PathBuf, PathBuf, u64, i64, i64);

fn as_it_is(asked: &Path) -> Option<FileThen> {
    use std::os::unix::fs::MetadataExt as _;
    let real = asked.canonicalize().ok()?;
    let now = real.metadata().ok()?;
    Some((
        asked.to_path_buf(),
        real,
        now.len(),
        now.mtime(),
        now.mtime_nsec(),
    ))
}

impl Known {
    fn still_holds(&self) -> bool {
        self.files
            .iter()
            .all(|then| as_it_is(&then.0).as_ref() == Some(then))
            && self
                .by_version
                .is_none_or(|asked| asked.elapsed() < VERSION_LASTS)
    }
}

fn judge(program: &str) -> Option<Judged> {
    remembered(|known| {
        let (judged, new) = judge_by(program, known)?;
        Some((judged, new && judged.tried))
    })
}

/// Whether the Ratarmount that is running as the process `command` reads every
/// ZIP right: `Some(true)` only when that very Python (`running`, where
/// `/proc/PID/exe` leads) was tried and reads right, and it, its ZIP reader and
/// its Ratarmount are all older than `since`, when the process began: one that
/// was started before an update still runs the old code. `Some(false)`: tried,
/// and it reads wrong. `None`: not known. May start a program: never on the
/// window's thread.
// Asked by the turns of mounted games, which follow in their own change.
#[allow(dead_code)]
pub(crate) fn running_one_reads_right(
    command: &[String],
    running: &Path,
    since: SystemTime,
) -> Option<bool> {
    remembered(|known| running_by(command, running, since, known))
}

fn running_by(
    command: &[String],
    running: &Path,
    since: SystemTime,
    known: &mut FoundOut,
) -> Option<(bool, bool)> {
    let (python, rest) = command.split_first()?;
    let python = Path::new(python);
    let name = python.file_name()?.to_str()?;
    // Not by its bare name: which installation that was is not known here.
    if !python.is_absolute()
        || !name.starts_with("python")
        || python.canonicalize().ok()? != running
    {
        return None;
    }
    let switches: Vec<&String> = rest
        .iter()
        .take_while(|word| word.starts_with('-') && *word != "-m" && *word != "-c")
        .collect();
    let is_ratarmount = match &rest[switches.len()..] {
        [module, name, ..] if module == "-m" => name == "ratarmount",
        [script, ..] => Path::new(script).file_name()? == "ratarmount",
        [] => false,
    };
    if !is_ratarmount {
        return None;
    }
    let key = std::iter::once(&command[0])
        .chain(switches.iter().copied())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    let new = !known.get(&key).is_some_and(Known::still_holds);
    if new {
        let python_file = as_it_is(python)?;
        let said = answer(
            Command::new(python)
                .args(&switches)
                .arg("-c")
                .arg(TRIAL)
                .current_dir("/"),
        )?;
        let mut said = said.lines();
        let faulty = match said.next().map(str::trim) {
            Some("reads right") => false,
            Some("reads wrong") => true,
            _ => return None,
        };
        let files = std::iter::once(python_file)
            .chain(said.filter_map(|file| as_it_is(Path::new(file))))
            .collect();
        let judged = Judged {
            faulty,
            tried: true,
            python: None,
        };
        known.insert(
            key.clone(),
            Known {
                files,
                judged,
                by_version: None,
            },
        );
    }
    let tried = known.get(&key)?;
    if tried.judged.faulty {
        return Some((false, new));
    }
    let has = |part: &str| {
        tried
            .files
            .iter()
            .any(|file| file.0.to_string_lossy().contains(part))
    };
    // The folder the installation is in counts too: it may have been
    // exchanged as a whole, with files that are older than that.
    let installation = python.parent().and_then(Path::parent);
    let as_it_began = has("zipfile")
        && has("/ratarmount/")
        && has("/ratarmountcore/")
        && tried
            .files
            .iter()
            .flat_map(|file| [file.0.as_path(), file.1.as_path()])
            .chain(installation)
            .all(|file| unchanged_since(file, since));
    if as_it_began { Some((true, new)) } else { None }
}

/// Neither written, exchanged nor pointed elsewhere since `since`. The clock
/// of a process's start is coarse, so a moment before it counts as after.
fn unchanged_since(file: &Path, since: SystemTime) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    const COARSE: Duration = Duration::from_secs(2);
    let Ok(now) = file.symlink_metadata() else {
        return false;
    };
    let Ok(seconds) = u64::try_from(now.ctime()) else {
        return false;
    };
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds) + COARSE < since
}

/// Asks with what was found out before; `ask` also says whether something new
/// was tried, which is then kept.
fn remembered<T>(ask: impl FnOnce(&mut FoundOut) -> Option<(T, bool)>) -> Option<T> {
    static KNOWN: OnceLock<Mutex<FoundOut>> = OnceLock::new();
    let store = if cfg!(test) {
        None
    } else {
        crate::app_dirs::data_path(FOUND_OUT).ok()
    };
    let known = KNOWN.get_or_init(|| {
        let saved = store
            .as_deref()
            .and_then(|store| std::fs::read(store).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        Mutex::new(saved.unwrap_or_default())
    });
    let mut known = known
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (answer, new) = ask(&mut known)?;
    let tried: HashMap<&String, &Known> = known
        .iter()
        .filter(|(_, known)| known.judged.tried)
        .collect();
    if new
        && let Some(store) = store
        && let Ok(text) = serde_json::to_string(&tried)
        && let Err(error) = crate::atomic_write_text(&store, &text)
    {
        log::warn!("what is known about Ratarmount was not kept: {error}");
    }
    Some(answer)
}

/// What `program` does, and whether that had to be found out now. `None` when
/// neither its Python nor its version can be asked.
fn judge_by(program: &str, known: &mut FoundOut) -> Option<(Judged, bool)> {
    let path = found(program)?;
    let key = path.display().to_string();
    if let Some(known) = known.get(&key).filter(|known| known.still_holds()) {
        return Some((known.judged, false));
    }
    let program_file = as_it_is(&path)?;
    let python = answer(Command::new(&path).arg("--version"))
        .as_deref()
        .and_then(python_said);
    let trial = its_python(&path)
        .and_then(|mut python| answer(python.arg("-c").arg(TRIAL).current_dir("/")));
    let mut said = trial.as_deref().unwrap_or_default().lines();
    let tried = match said.next().map(str::trim) {
        Some("reads right") => Some(false),
        Some("reads wrong") => Some(true),
        _ => None,
    };
    // No answer at all may be a slow moment: not kept.
    let judged = Judged {
        faulty: tried.or_else(|| python.map(has_the_fault))?,
        tried: tried.is_some(),
        python,
    };
    let files = std::iter::once(program_file)
        .chain(said.filter_map(|file| as_it_is(Path::new(file))))
        .collect();
    let by_version = (!judged.tried).then(Instant::now);
    known.insert(
        key,
        Known {
            files,
            judged,
            by_version,
        },
    );
    Some((judged, true))
}

/// The Python a script runs on: named in its first line, or started by a small
/// shell wrapper (`exec /its/own/python -m ratarmount "$@"`). `None` for any
/// other program, an AppImage for example.
fn its_python(program: &Path) -> Option<Command> {
    const WRAPPER_LIMIT: u64 = 4096;
    let mut text = Vec::new();
    std::fs::File::open(program)
        .ok()?
        .take(WRAPPER_LIMIT)
        .read_to_end(&mut text)
        .ok()?;
    let text = String::from_utf8_lossy(&text);
    let mut lines = text.lines();
    let mut words = lines.next()?.strip_prefix("#!")?.split_whitespace();
    let runs = words.next()?;
    let rest: Vec<&str> = words.collect();
    let is = |path: &str, name: &str| {
        let last = path.rsplit('/').next().unwrap_or_default();
        last.starts_with(name)
    };
    if is(runs, "python") || (is(runs, "env") && rest.first().is_some_and(|n| is(n, "python"))) {
        let mut command = Command::new(runs);
        command.args(rest);
        return Some(command);
    }
    let started = lines.find_map(|line| line.trim().strip_prefix("exec "))?;
    let mut words = started.split_whitespace();
    let python = words.next()?.trim_matches(['"', '\'']);
    if !python.starts_with('/') || python.contains('$') || !is(python, "python") {
        return None;
    }
    let mut command = Command::new(python);
    // Its own switches ("-I"), up to what it runs.
    command.args(words.take_while(|word| word.starts_with('-') && !word.starts_with("-m")));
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
            "{program}{} is not used: {}. Choose another in Settings, under {SETTINGS_PLACE}",
            judged.named(),
            judged.in_words()
        )),
        Some(judged) => Ok(format!(
            "{program}{} is used for archives; {}",
            judged.named(),
            judged.in_words()
        )),
        None => Err(format!(
            "{program} was not found or cannot be tried; it is not used. Choose another in Settings, under {SETTINGS_PLACE}"
        )),
    }
}

/// The part of Settings that holds the choice.
pub const SETTINGS_PLACE: &str = "Play discs from a ZIP or a 7z or RAR";

/// What Settings shows about the programs, in plain words. May start them:
/// never on the window's thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct About {
    /// The program used when nothing else is chosen, and what it does.
    pub usual: String,
    /// The one found on this computer that takes the ZIPs the usual one could
    /// misread.
    pub stands_in: Option<String>,
    /// The chosen one, and whether it is used.
    pub chosen: Option<(bool, String)>,
}

pub fn about() -> About {
    let configured =
        crate::Config::load_default().map_or_else(|_| "ratarmount".into(), |c| c.ratarmount_bin);
    let program = crate::emulator_download::ratarmount::resolved_ratarmount(&configured);
    let judged = judge(&program);
    let own = crate::emulator_download::ratarmount::own_program();
    let stands_in = judged
        .filter(|judged| judged.faulty)
        .and_then(|_| {
            own.into_iter()
                .chain(on_this_computer())
                .filter_map(|other| judge(&other).map(|judged| (other, judged)))
                .filter(|(_, judged)| !judged.faulty)
                .max_by_key(|(_, judged)| judged.tried)
        })
        .map(|(other, judged)| {
            format!(
                "For those ZIPs EmuWiz uses {other}{}, found on this computer; {}.",
                judged.named(),
                judged.in_words()
            )
        });
    let usual = match judged {
        Some(judged) => format!("{program}{}, {}.", judged.named(), judged.in_words()),
        None if crate::command_available(&program) => {
            format!("{program} is there. How it reads ZIPs could not be tried.")
        }
        None => crate::ratarmount_not_found(&configured),
    };
    About {
        usual,
        stands_in,
        chosen: corrected_named().map(|program| match about_corrected(&program) {
            Ok(said) => (true, said),
            Err(why) => (false, why),
        }),
    }
}

/// Chooses `program` for archives, or the usual one again with `None`. One that
/// has the fault or cannot be tried is refused and nothing changes. May start
/// it: never on the window's thread.
pub fn choose_corrected(program: Option<&Path>) -> Result<(), String> {
    let store = crate::app_dirs::config_path(SETTING).map_err(|error| error.to_string())?;
    let Some(program) = program else {
        return match std::fs::remove_file(&store) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("The choice could not be removed: {error}"))
            }
            _ => Ok(()),
        };
    };
    let name = program
        .to_str()
        .filter(|name| !name.contains('\n') && program.is_absolute())
        .ok_or("This path cannot be kept as a setting.")?;
    match judge(name) {
        Some(judged) if !judged.faulty => crate::atomic_write_text(&store, &format!("{name}\n"))
            .map_err(|error| error.to_string()),
        Some(judged) => Err(format!(
            "This Ratarmount{} can read some ZIPs wrongly as well. Nothing was changed.",
            judged.named()
        )),
        None => Err(
            "This is no Ratarmount that could be tried: it did not start or say its version. Nothing was changed."
                .into(),
        ),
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
            let (faulty, tried, python) = match program {
                "old" | "old-too" => (true, true, (3, 12, 3)),
                "new" => (false, true, (3, 14, 8)),
                "new-by-version" => (false, false, (3, 14, 8)),
                _ => return None,
            };
            Some(Judged {
                faulty,
                tried,
                python: Some(python),
            })
        };
        let choose = |configured: &str, corrected: Option<&str>, own: Option<&str>, exposed| {
            let others = || own.map(str::to_string).into_iter().collect();
            choose_with(configured, corrected, &others, &|| exposed, &judge)
        };
        let ok = |program: &str| Ok(program.to_string());
        // The corrected one is preferred for every archive.
        assert_eq!(choose("old", Some("new"), None, false), ok("new"));
        assert_eq!(choose("old", Some("new"), None, true), ok("new"));
        // Without one, everything goes on as before, but for the exposed ZIP.
        assert_eq!(choose("old", None, None, false), ok("old"));
        let why = choose("old", None, None, true).unwrap_err();
        assert!(
            why.contains("3.12.3") && why.contains(SETTINGS_PLACE),
            "{why}"
        );
        assert_eq!(choose("new", None, None, true), ok("new"));
        assert_eq!(choose("old", None, Some("new"), true), ok("new"));
        assert_eq!(choose("silent", None, None, true), ok("silent"));
        // One that was tried comes before one that only should by its version.
        let by_version = "new-by-version";
        assert_eq!(choose(by_version, None, Some("new"), true), ok("new"));
        assert_eq!(
            choose("old", Some(by_version), Some("new"), true),
            ok("new")
        );
        assert_eq!(choose("old", None, Some(by_version), true), ok(by_version));
        assert_eq!(choose("silent", None, Some("new"), true), ok("new"));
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

    fn program(path: &Path, text: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Only a version to go by: never said to be confirmed, and never saved as
    /// known, since what lies behind the program may change unseen.
    #[test]
    fn a_version_alone_confirms_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("any name");
        let name = path.to_str().unwrap();
        let mut known = FoundOut::new();
        for (version, faulty) in [("3.12.3", true), ("3.14.10", false)] {
            program(
                &path,
                &format!("#!/bin/sh\necho ratarmount\necho '  cpython {version}'\n"),
            );
            let (judged, new) = judge_by(name, &mut known).unwrap();
            assert!(new && !judged.tried);
            assert_eq!(judged.faulty, faulty);
            assert!(judged.in_words().starts_with("by its version"));
            assert!(!judge_by(name, &mut known).unwrap().1);
        }
        let said = about_corrected(name).unwrap();
        assert!(
            said.contains("3.14.10") && said.contains("could not be tried"),
            "{said}"
        );
        known.values_mut().for_each(|known| {
            known.by_version = Instant::now().checked_sub(VERSION_LASTS);
        });
        assert!(judge_by(name, &mut known).unwrap().1, "soon asked again");
        assert!(about_corrected("/nowhere/ratarmount").is_err());
        assert!(choose_corrected(Some(Path::new("/nowhere/ratarmount"))).is_err());
    }

    /// What its Python does decides, whatever number it gives: a distribution
    /// may have corrected an old one. It is tried once, also over a restart,
    /// and again when the program, its Python or a package was replaced.
    #[test]
    fn a_program_is_tried_once_and_again_when_any_part_of_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let python = dir.path().join("python3-made-up");
        let package = dir.path().join("METADATA");
        let tries = dir.path().join("tries");
        let path = dir.path().join("ratarmount");
        let name = path.to_str().unwrap();
        // Given "-c" it answers the trial, else its version.
        let python_that = |does: &str| {
            program(
                &python,
                &format!(
                    "#!/bin/sh\nfor a; do [ \"$a\" = -c ] && {{ echo x >> '{}'; echo 'reads {does}'; echo '{}'; echo '{}'; exit; }}; done\necho 'cpython 3.12.3'\n",
                    tries.display(),
                    python.display(),
                    package.display()
                ),
            );
        };
        let tried = || std::fs::read_to_string(&tries).unwrap().lines().count();
        std::fs::write(&package, "Version: 1").unwrap();
        python_that("wrong");
        program(&path, &format!("#!{}\n", python.display()));
        let mut known = FoundOut::new();
        let (judged, _) = judge_by(name, &mut known).unwrap();
        assert!(judged.faulty && judged.tried);
        // Saved and read back: not tried again.
        let saved = serde_json::to_string(&known).unwrap();
        let mut known: FoundOut = serde_json::from_str(&saved).unwrap();
        assert_eq!(judge_by(name, &mut known), Some((judged, false)));
        assert_eq!(tried(), 1);
        // Its Python replaced, the program itself untouched.
        python_that("right ");
        let (judged, new) = judge_by(name, &mut known).unwrap();
        assert!(new && judged.tried && !judged.faulty);
        assert!(judged.in_words().starts_with("tried here"));
        // A package updated.
        std::fs::write(&package, "Version: 1.10").unwrap();
        assert!(judge_by(name, &mut known).unwrap().1);
        assert_eq!(tried(), 3);
        // The same Python behind a small shell wrapper is found as well.
        program(
            &path,
            &format!(
                "#!/bin/sh\nexec \"{}\" -I -m ratarmount \"$@\"\n",
                python.display()
            ),
        );
        let (judged, new) = judge_by(name, &mut known).unwrap();
        assert!(new && judged.tried && !judged.faulty);
        let command = its_python(&path).unwrap();
        assert_eq!(command.get_program(), python.as_os_str());
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["-I"]);
        program(&path, "#!/bin/sh\nexec true\n");
        assert!(its_python(&path).is_none());
    }

    /// The trial itself, where there is a Python: its number says which.
    #[test]
    fn the_trial_agrees_with_a_python_that_has_no_fault() {
        let Some(number) = answer(Command::new("python3").args([
            "-c",
            "import sys; print('cpython %d.%d.%d' % sys.version_info[:3])",
        ])) else {
            eprintln!("NOT RUN: there is no python3 here");
            return;
        };
        let said = answer(Command::new("python3").args(["-c", TRIAL])).unwrap();
        let mut lines = said.lines();
        let does = lines.next().unwrap();
        assert!(["reads right", "reads wrong"].contains(&does), "{said}");
        if !has_the_fault(python_said(&number).unwrap()) {
            assert_eq!(does, "reads right");
        }
        // Its Python and its ZIP reader at least.
        assert!(lines.filter(|file| Path::new(file).is_file()).count() >= 2);
    }

    #[test]
    fn every_ratarmount_where_programs_are_kept_is_found_once() {
        let dir = tempfile::tempdir().unwrap();
        let [first, second, without] = ["first", "second", "without"].map(|d| dir.path().join(d));
        for made in [&first, &second, &without] {
            std::fs::create_dir(made).unwrap();
        }
        let programs = [&first, &second].map(|d| d.join("ratarmount"));
        for program in &programs {
            std::fs::write(program, "").unwrap();
        }
        let found = ratarmounts_in(&[first.clone(), without, second, first, "bin".into()]);
        assert_eq!(found, programs.map(|path| path.display().to_string()));
    }

    /// No corrected Ratarmount anywhere: every archive but the ZIP that the
    /// usual one could misread is opened with the usual one, as before.
    #[test]
    fn without_a_corrected_ratarmount_all_other_archives_open_as_before() {
        use zip::CompressionMethod::{Deflated, Stored};
        let dir = tempfile::tempdir().unwrap();
        let zip_of = |name: &str, methods: &[zip::CompressionMethod]| {
            let path = dir.path().join(name);
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for (index, method) in methods.iter().enumerate() {
                let options = zip::write::SimpleFileOptions::default().compression_method(*method);
                writer.start_file(format!("{index}.bin"), options).unwrap();
                writer.write_all(&[5; 300]).unwrap();
            }
            writer.finish().unwrap();
            path
        };
        let other = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let judge = |_: &str| {
            Some(Judged {
                faulty: true,
                tried: true,
                python: Some((3, 12, 3)),
            })
        };
        let nothing_else = Vec::new;
        let choose = |archive: &Path| {
            choose_with("usual", None, &nothing_else, &|| exposed(archive), &judge)
        };
        for archive in [
            zip_of("one.zip", &[Stored]),
            zip_of("packed.zip", &[Deflated, Deflated]),
            other("game.7z", b"7z\xbc\xaf\x27\x1c"),
            other("game.rar", b"Rar!\x1a\x07\x01\x00"),
            other("game.tar.gz", b"\x1f\x8b\x08"),
        ] {
            assert_eq!(choose(&archive), Ok("usual".to_string()), "{archive:?}");
        }
        assert!(choose(&zip_of("tracks.zip", &[Stored, Stored])).is_err());
    }

    #[test]
    fn a_running_one_is_trusted_only_as_it_was_when_it_began() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = |name: &str, text: &str| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        let parts = ["zipfile.py", "ratarmount/i.py", "ratarmountcore/i.py"]
            .map(|name| file(name, "x").display().to_string());
        let python = |name: &str, says: &str, parts: &[String]| {
            let text = format!(
                "#!/bin/sh\necho '{says}'\necho '{}'\n",
                parts.join("'\necho '")
            );
            let path = file(name, &text);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let right = python("a/bin/python", "reads right", &parts);
        let wrong = python("b/bin/python", "reads wrong", &parts);
        let without = python("c/bin/python", "reads right", &parts[..1]);
        let later = SystemTime::now() + Duration::from_secs(60);
        let asked = |command: &[&str], running: &Path, since| {
            let command: Vec<String> = command.iter().map(|word| word.to_string()).collect();
            running_by(&command, running, since, &mut FoundOut::new()).map(|(right, _)| right)
        };
        let name = right.to_str().unwrap();
        let module = [name, "-I", "-m", "ratarmount", "/games", "/mnt"];
        assert_eq!(asked(&module, &right, later), Some(true));
        let script = [name, "/usr/local/bin/ratarmount", "/games"];
        assert_eq!(asked(&script, &right, later), Some(true));
        let bad = [wrong.to_str().unwrap(), "-m", "ratarmount"];
        assert_eq!(asked(&bad, &wrong, later), Some(false));
        // Began before the files were as they are now.
        let before = SystemTime::now() - Duration::from_secs(60);
        assert_eq!(asked(&module, &right, before), None);
        // Another program runs, or it is not known which one it was.
        assert_eq!(asked(&module, &wrong, later), None);
        assert_eq!(asked(&["python", "-m", "ratarmount"], &right, later), None);
        assert_eq!(asked(&[name, "-c", "ratarmount"], &right, later), None);
        assert_eq!(asked(&[name, "-m", "http.server"], &right, later), None);
        assert_eq!(asked(&["/x/ratarmount.AppImage"], &right, later), None);
        let bare = [without.to_str().unwrap(), "-m", "ratarmount"];
        assert_eq!(asked(&bare, &without, later), None);
    }
}
