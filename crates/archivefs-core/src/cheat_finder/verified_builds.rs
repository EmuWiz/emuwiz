//! Which exact emulator builds Cheat Finder has been checked on.
//!
//! An emulator updates by itself (Flatpak). Changing values in a running
//! game is only trusted on a build where it was seen to work, so a session
//! asks here first: a build that shipped as tested, or one this machine's
//! own compatibility check has passed, may be used. A pass is remembered
//! for that exact build, so the check is not repeated. Nothing here stops
//! an update, and ordinary play never asks.
//!
//! [`VerifiedBuilds::answer`] is the fuller record (owner 2026-12-13), for
//! every part of EmuWiz that needs to know what a build can do: for one exact
//! combination of programs, one [`Verdict`] per [`Ability`]. An update changes
//! a program's hash, so its answers are simply not here and the check runs
//! again; nothing has to be approved or added by a developer. Each ability is
//! answered on its own: a check of patches neither replaces nor vouches for a
//! check of memory. No answer means "not checked", never "works".

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "verified-emulator-builds.json";
const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedBuild {
    /// The Cheat Finder profile, e.g. `playstation-2-pcsx2`.
    pub backend: String,
    /// The exact build: a Flatpak deployment's commit.
    pub build: String,
    pub checked_at_unix: u64,
}

/// What a check found for one operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Works,
    /// Tried, and it does not work. Why, in plain words: pages show it as
    /// it is.
    Fails(String),
    /// Not known. Why, for people. Never shown as working, and never kept:
    /// it is asked again next time.
    NotChecked(String),
}

impl Verdict {
    pub fn works(&self) -> bool {
        *self == Self::Works
    }
}

/// Something a build can or cannot do, for any use: cheats, Museum Explore,
/// restorations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ability<'a> {
    /// The game's memory can be read and searched.
    ReadMemory,
    /// A change arrives, and stays inside the game's memory.
    WriteMemory,
    /// Every address means the same as on the builds EmuWiz was tested with,
    /// so an address saved there can be used here.
    SameAddresses,
    /// A value can be held while the game runs.
    HoldValue,
    /// What was turned on in this way (`memory` for a held value, or a code
    /// format such as `gameshark`) is let go when it is turned off, without
    /// a restart. One build can differ by format, so there is no "any".
    LetGo(&'a str),
    /// A patch of this format (`ips`, `bps`, ...) is applied as the game is
    /// loaded, without changing its file.
    LoadPatch(&'a str),
    /// A save state made by this other build (its part's SHA-256 or commit)
    /// loads here. Every maker is its own question: one answer says nothing
    /// about states of a third build.
    LoadStateFrom(&'a str),
}

impl Ability<'_> {
    fn id(self) -> String {
        match self {
            Self::ReadMemory => "read_memory".into(),
            Self::WriteMemory => "write_memory".into(),
            Self::SameAddresses => "same_addresses".into(),
            Self::HoldValue => "hold_value".into(),
            Self::LetGo(way) => format!("let_go:{}", way.to_ascii_lowercase()),
            Self::LoadPatch(format) => format!("load_patch:{}", format.to_ascii_lowercase()),
            Self::LoadStateFrom(build) => {
                format!("load_state_from:{}", build.to_ascii_lowercase())
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Answer {
    verdict: Verdict,
    /// The version of the check that found it. A newer check asks again.
    check: u32,
    at_unix: u64,
}

/// What was found for one exact combination of programs.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CheckedBuild {
    /// The machine and emulator, e.g. the Cheat Finder profile
    /// `mega-drive-genesis-plus-gx`.
    backend: String,
    /// What was running: the SHA-256 of each program file, or a Flatpak
    /// commit, always in the same order for one backend.
    parts: Vec<String>,
    /// By [`Ability::id`]; text, so an older EmuWiz can read a record that
    /// has an ability it does not know.
    answers: BTreeMap<String, Answer>,
}

/// Answers kept; the oldest go first.
const MAX_CHECKED: usize = 256;

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    builds: Vec<VerifiedBuild>,
    #[serde(default)]
    checked: Vec<CheckedBuild>,
}

/// The record as text of at most [`MAX_BYTES`], so it can always be read
/// back. The oldest answers go first: what is gone is only checked again.
fn text_that_fits(stored: &mut Stored) -> Result<String, String> {
    loop {
        let text = serde_json::to_string_pretty(stored).map_err(|e| e.to_string())?;
        if text.len() as u64 <= MAX_BYTES {
            return Ok(text);
        }
        if stored.checked.len() > 1 {
            stored.checked.remove(0);
            continue;
        }
        let oldest = stored.checked.first_mut().and_then(|build| {
            let oldest = build.answers.iter().min_by_key(|(_, a)| a.at_unix)?;
            let id = oldest.0.clone();
            build.answers.remove(&id)
        });
        if oldest.is_none() {
            if stored.builds.is_empty() {
                return Err("the record of checked builds is too large to keep".into());
            }
            stored.builds.remove(0);
        }
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The builds remembered under one EmuWiz data folder.
#[derive(Debug, Clone)]
pub struct VerifiedBuilds {
    folder: PathBuf,
}

/// A build id as it may be stored and shown: short plain text.
pub fn plain_build(build: &str) -> bool {
    (1..=128).contains(&build.len())
        && build
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

impl VerifiedBuilds {
    pub fn at(folder: &Path) -> Self {
        Self {
            folder: folder.to_path_buf(),
        }
    }

    fn file(&self) -> PathBuf {
        self.folder.join(FILE_NAME)
    }

    fn load(&self) -> Result<Stored, String> {
        let file = self.file();
        let meta = match std::fs::symlink_metadata(&file) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::default()),
            Err(e) => return Err(format!("{}: {e}", file.display())),
        };
        if !meta.is_file() || meta.len() > MAX_BYTES {
            return Err(format!("{} is not a plain small file", file.display()));
        }
        let text =
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))
    }

    /// True when `build` shipped as tested (`built_in`) or a check on this
    /// machine passed for exactly it. A record that cannot be read verifies
    /// nothing.
    pub fn is_verified(&self, backend: &str, build: &str, built_in: &[&str]) -> bool {
        built_in.contains(&build)
            || self.load().is_ok_and(|stored| {
                stored
                    .builds
                    .iter()
                    .any(|b| b.backend == backend && b.build == build)
            })
    }

    /// Remembers a passed check for exactly this build.
    pub fn record(&self, backend: &str, build: &str) -> Result<(), String> {
        if !plain_build(build) || !plain_build(backend) {
            return Err("this build has no plain id to remember".into());
        }
        let mut stored = self.load()?;
        if stored
            .builds
            .iter()
            .any(|b| b.backend == backend && b.build == build)
        {
            return Ok(());
        }
        stored.builds.push(VerifiedBuild {
            backend: backend.into(),
            build: build.into(),
            checked_at_unix: now_unix(),
        });
        self.save(&mut stored)
    }

    /// What check `check` found for `ability` with exactly these programs.
    /// `None`: not answered (or the record cannot be read), so ask again.
    pub fn answer(
        &self,
        backend: &str,
        parts: &[&str],
        ability: Ability<'_>,
        check: u32,
    ) -> Option<Verdict> {
        let id = ability.id();
        self.load()
            .ok()?
            .checked
            .into_iter()
            .find(|c| c.backend == backend && c.parts == parts)?
            .answers
            .remove(&id)
            .filter(|a| a.check == check)
            .map(|a| a.verdict)
    }

    /// Whether check `check` proved `ability` for `part` (a program's
    /// SHA-256) with any of the programs it was tried with. For what depends
    /// on one part alone, e.g. a core's addresses.
    pub fn part_can(&self, backend: &str, part: &str, ability: Ability<'_>, check: u32) -> bool {
        let id = ability.id();
        self.load().is_ok_and(|stored| {
            stored.checked.iter().any(|c| {
                c.backend == backend
                    && c.parts.iter().any(|p| p.eq_ignore_ascii_case(part))
                    && c.answers
                        .get(&id)
                        .is_some_and(|a| a.check == check && a.verdict.works())
            })
        })
    }

    /// Remembers what check `check` found, in place of older answers for the
    /// same programs and abilities; other abilities keep theirs.
    /// [`Verdict::NotChecked`] is not an answer and is not kept.
    pub fn record_answers(
        &self,
        backend: &str,
        parts: &[&str],
        check: u32,
        found: &[(Ability<'_>, Verdict)],
    ) -> Result<(), String> {
        let ids: Vec<String> = found.iter().map(|(ability, _)| ability.id()).collect();
        if parts.is_empty()
            || !plain_build(backend)
            || !parts.iter().all(|p| plain_build(p))
            || !ids
                .iter()
                .all(|id| id.split_once(':').is_none_or(|(_, of)| plain_build(of)))
        {
            return Err("this build has no plain id to remember".into());
        }
        let mut stored = self.load()?;
        let old = stored
            .checked
            .iter()
            .position(|c| c.backend == backend && c.parts == parts);
        let mut build = old.map_or_else(
            || CheckedBuild {
                backend: backend.into(),
                parts: parts.iter().map(|p| (*p).to_string()).collect(),
                answers: BTreeMap::new(),
            },
            |i| stored.checked.remove(i),
        );
        for (id, (_, verdict)) in ids.into_iter().zip(found) {
            if !matches!(verdict, Verdict::NotChecked(_)) {
                build.answers.insert(
                    id,
                    Answer {
                        verdict: verdict.clone(),
                        check,
                        at_unix: now_unix(),
                    },
                );
            }
        }
        if build.answers.is_empty() {
            return Ok(());
        }
        stored.checked.push(build);
        let extra = stored.checked.len().saturating_sub(MAX_CHECKED);
        stored.checked.drain(..extra);
        self.save(&mut stored)
    }

    fn save(&self, stored: &mut Stored) -> Result<(), String> {
        let text = text_that_fits(stored)?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.folder)
            .map_err(|e| format!("{}: {e}", self.folder.display()))?;
        // Written whole beside the record, then renamed over it.
        let staged = self
            .folder
            .join(format!(".{FILE_NAME}.{}.new", std::process::id()));
        let result = (|| {
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&staged)?;
            out.write_all(text.as_bytes())?;
            out.sync_all()?;
            std::fs::rename(&staged, self.file())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        result.map_err(|e| format!("{}: {e}", self.file().display()))
    }
}

/// The deployment of a Flatpak application in one installation (`user_dir`:
/// the per-user one, or the system-wide one) that `flatpak run` would start
/// now: the commit its `active` link names.
pub fn installed_flatpak_commit(user_dir: &Path, app_id: &str) -> Result<String, String> {
    let link = user_dir.join("app").join(app_id).join("current/active");
    let not_found = || format!("{app_id} is not installed as a Flatpak application");
    let target = std::fs::read_link(&link).map_err(|_| not_found())?;
    target
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
        .ok_or_else(not_found)
}

/// Where Flatpak keeps system-wide applications (what a plain
/// `flatpak install` uses): Flatpak's own variable, when set.
pub fn flatpak_system_dir() -> PathBuf {
    std::env::var_os("FLATPAK_SYSTEM_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/var/lib/flatpak"))
}

/// The deployment `flatpak run` would start, looking in the per-user
/// installation first and then in the system-wide one, as Flatpak does.
/// The flag: it is the system-wide installation.
pub fn installed_flatpak(
    user_dir: &Path,
    system_dir: &Path,
    app_id: &str,
) -> Result<(String, bool), String> {
    installed_flatpak_commit(user_dir, app_id)
        .map(|commit| (commit, false))
        .or_else(|_| installed_flatpak_commit(system_dir, app_id).map(|commit| (commit, true)))
        .map_err(|_| format!("{app_id} is not installed as a Flatpak application"))
}

/// What a person is told when their emulator's build has not been checked.
pub fn unchecked_message(emulator: &str, build: &str, how_to_check: &str) -> String {
    let short: String = build.chars().take(12).collect();
    format!(
        "Cheat Finder has not been checked with this version of {emulator} yet (build {short}). \
         {emulator} was probably updated. Playing the game normally is not affected. To check \
         this version now, in a session of its own that touches none of your saves, \
         {how_to_check}. A pass is remembered for this version."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_passed_check_is_remembered_for_exactly_that_build() {
        let tmp = tempfile::tempdir().unwrap();
        let builds = VerifiedBuilds::at(&tmp.path().join("data"));
        let (shipped, updated) = ("a".repeat(64), "b".repeat(64));
        assert!(builds.is_verified("ps2", &shipped, &[&shipped]));
        assert!(!builds.is_verified("ps2", &updated, &[&shipped]));
        builds.record("ps2", &updated).unwrap();
        builds.record("ps2", &updated).unwrap();
        assert!(builds.is_verified("ps2", &updated, &[&shipped]));
        // Another backend, or another build, is not verified by it.
        assert!(!builds.is_verified("xbox", &updated, &[]));
        assert!(!builds.is_verified("ps2", &"c".repeat(64), &[]));
        let text = std::fs::read_to_string(tmp.path().join("data").join(FILE_NAME)).unwrap();
        assert_eq!(text.matches(&updated).count(), 1);
    }

    #[test]
    fn a_record_that_cannot_be_read_verifies_nothing_and_is_not_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(FILE_NAME), "not json").unwrap();
        let builds = VerifiedBuilds::at(tmp.path());
        assert!(!builds.is_verified("ps2", &"b".repeat(64), &[]));
        assert!(builds.record("ps2", &"b".repeat(64)).is_err());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(FILE_NAME)).unwrap(),
            "not json"
        );
        assert!(builds.record("ps2", "../x").is_err());
    }

    #[test]
    fn a_record_that_grows_too_large_drops_its_oldest_answers_and_stays_readable() {
        let tmp = tempfile::tempdir().unwrap();
        let builds = VerifiedBuilds::at(tmp.path());
        builds.record("ps2", &"b".repeat(64)).unwrap();
        let long = Verdict::Fails("why ".repeat(60_000));
        for core in ["one", "two", "three", "four", "five", "six"] {
            builds
                .record_answers("gb", &[core], 1, &[(Ability::WriteMemory, long.clone())])
                .unwrap();
        }
        let file = std::fs::metadata(tmp.path().join(FILE_NAME)).unwrap();
        assert!(file.len() <= MAX_BYTES);
        let answer = |core| builds.answer("gb", &[core], Ability::WriteMemory, 1);
        assert_eq!(answer("one"), None, "the oldest made room");
        assert_eq!(answer("six"), Some(long.clone()));
        assert!(builds.is_verified("ps2", &"b".repeat(64), &[]));
        // One build with too many answers keeps as many as fit.
        let formats: Vec<String> = (0..6).map(|i| format!("f{i}")).collect();
        let found: Vec<_> = formats
            .iter()
            .map(|f| (Ability::LoadPatch(f), long.clone()))
            .collect();
        builds.record_answers("gb", &["seven"], 1, &found).unwrap();
        assert!(std::fs::metadata(tmp.path().join(FILE_NAME)).unwrap().len() <= MAX_BYTES);
        assert_eq!(
            builds.answer("gb", &["seven"], Ability::LoadPatch("f5"), 1),
            Some(long)
        );
    }

    #[test]
    fn an_answer_is_for_exactly_those_programs_and_that_check() {
        let tmp = tempfile::tempdir().unwrap();
        let builds = VerifiedBuilds::at(tmp.path());
        let (front, core, updated) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let parts = [front.as_str(), core.as_str()];
        let write = Ability::WriteMemory;
        builds.record("ps2", &front).unwrap();
        let record = |of: Ability<'_>, verdict: Verdict| {
            builds
                .record_answers("mega", &parts, 1, &[(of, verdict)])
                .unwrap();
        };
        assert_eq!(builds.answer("mega", &parts, write, 1), None);
        // What was not found out is asked again, not remembered.
        record(write, Verdict::NotChecked("no room".into()));
        assert_eq!(builds.answer("mega", &parts, write, 1), None);
        record(write, Verdict::Fails("it did not arrive".into()));
        record(write, Verdict::Works);
        assert_eq!(
            builds.answer("mega", &parts, write, 1),
            Some(Verdict::Works)
        );
        // An updated program, another machine or a newer check: asked again.
        assert_eq!(builds.answer("mega", &[&front, &updated], write, 1), None);
        assert_eq!(builds.answer("mega", &[&updated, &core], write, 1), None);
        assert_eq!(builds.answer("snes", &parts, write, 1), None);
        assert_eq!(builds.answer("mega", &parts, write, 2), None);
        // Neither kind of record loses the other.
        assert!(builds.is_verified("ps2", &front, &[]));
        builds.record("ps2", &updated).unwrap();
        assert!(builds.answer("mega", &parts, write, 1).is_some());
        // A record of the older form, without answers, still reads.
        let old = tempfile::tempdir().unwrap();
        std::fs::write(old.path().join(FILE_NAME), r#"{"builds":[]}"#).unwrap();
        let old = VerifiedBuilds::at(old.path());
        let works = [(write, Verdict::Works)];
        old.record_answers("mega", &parts, 1, &works).unwrap();
        assert!(old.answer("mega", &parts, write, 1).is_some());
    }

    #[test]
    fn every_ability_is_answered_on_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let builds = VerifiedBuilds::at(tmp.path());
        let (front, core, other) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let parts = [front.as_str(), core.as_str()];
        let record = |check, found: &[(Ability<'_>, Verdict)]| {
            builds.record_answers("mega", &parts, check, found).unwrap();
        };
        record(1, &[(Ability::SameAddresses, Verdict::Works)]);
        // Another check, of another version, adds to it.
        let no = Verdict::Fails("the state is refused".into());
        record(
            7,
            &[
                (Ability::LoadPatch("IPS"), Verdict::Works),
                (Ability::LoadStateFrom(&other), no.clone()),
                (Ability::LetGo("gameshark"), Verdict::Works),
            ],
        );
        let answer = |ability, check| builds.answer("mega", &parts, ability, check);
        assert_eq!(answer(Ability::SameAddresses, 1), Some(Verdict::Works));
        assert_eq!(answer(Ability::LoadPatch("ips"), 7), Some(Verdict::Works));
        assert_eq!(answer(Ability::LoadPatch("bps"), 7), None);
        assert_eq!(answer(Ability::LoadStateFrom(&other), 7), Some(no));
        assert_eq!(answer(Ability::LoadStateFrom(&front), 7), None);
        assert_eq!(answer(Ability::LetGo("gameshark"), 7), Some(Verdict::Works));
        assert_eq!(answer(Ability::LetGo("gamegenie"), 7), None);
        assert_eq!(answer(Ability::WriteMemory, 1), None);
        assert!(builds.part_can("mega", &core, Ability::SameAddresses, 1));
        assert!(!builds.part_can("mega", &other, Ability::SameAddresses, 1));
        assert!(!builds.part_can("mega", &core, Ability::WriteMemory, 1));
        // An ability this EmuWiz does not know does not spoil the record.
        let file = tmp.path().join(FILE_NAME);
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("load_patch:ips", "make_tea")).unwrap();
        assert_eq!(answer(Ability::SameAddresses, 1), Some(Verdict::Works));
        record(1, &[(Ability::WriteMemory, Verdict::Works)]);
        assert!(std::fs::read_to_string(&file).unwrap().contains("make_tea"));
    }

    #[test]
    fn the_installed_build_is_the_one_flatpak_would_start() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app/net.pcsx2.PCSX2/current");
        std::fs::create_dir_all(&app).unwrap();
        let commit = "d".repeat(64);
        std::os::unix::fs::symlink(&commit, app.join("active")).unwrap();
        // A system-wide installation is found when there is no per-user one.
        let nowhere = tmp.path().join("none");
        assert_eq!(
            installed_flatpak(&nowhere, tmp.path(), "net.pcsx2.PCSX2"),
            Ok((commit.clone(), true))
        );
        assert_eq!(
            installed_flatpak(tmp.path(), &nowhere, "net.pcsx2.PCSX2"),
            Ok((commit.clone(), false))
        );
        assert!(installed_flatpak(&nowhere, &nowhere, "net.pcsx2.PCSX2").is_err());
        assert_eq!(
            installed_flatpak_commit(tmp.path(), "net.pcsx2.PCSX2").unwrap(),
            commit
        );
        assert!(installed_flatpak_commit(tmp.path(), "org.other.App").is_err());
        let message = unchecked_message("PCSX2", &commit, "run: emuwiz-cli cheat-finder check");
        assert!(message.contains("dddddddddddd)") && message.contains("not affected"));
    }
}
