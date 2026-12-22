//! Adds one verified published code to RetroArch's own cheat file for the
//! player's game, so nobody has to type it in.
//!
//! No writer or undo of its own: the file is written by the Cheat Finder's
//! export path ([`super::native_export`]: journal, exact backup, atomic
//! exchange, refused while RetroArch runs) and undone by
//! [`super::native_undo`], in History like every other cheat file.
//!
//! The game must be the exact file the code was verified on (its complete
//! SHA-1, checked by Explore's own check), and it must play in the RetroArch
//! core the code was tested on. The code goes in character for character, off or
//! on as the player chose. Everything already in the file stays as it is; a file
//! that cannot be read with certainty is left alone.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::native_export::{
    FileChange, StagedCht, append, cht_file_name, fold, read_certain, read_cht, same_entries,
    sha_hex, write_staged,
};
use super::native_undo;
use crate::patch_manager::{DestinationState, KnownDiscovery, KnownTier, assess_destination};
use crate::research_launch::{cheat_folder, cheat_folder_for_exact_game, platform_id};

/// Why EmuWiz does not add this code itself, or `None` when it can.
pub fn not_offered(entry: &KnownDiscovery) -> Option<&'static str> {
    let tested = entry.tier() == Some(KnownTier::Verified);
    let (Some(launch), Some(native)) = (entry.launch.as_ref().filter(|_| tested), &entry.native)
    else {
        return Some(if tested {
            "This code is verified, but its record does not name the RetroArch core it was tested \
             in, so EmuWiz does not add it for you. You can copy it."
        } else {
            "Nobody here has tested this code, so EmuWiz does not add it for you."
        });
    };
    if native.format != "retroarch_cht" || !is_plain_code(&native.code) {
        return Some(
            "This code is not written in a form EmuWiz can put in RetroArch's cheat file.",
        );
    }
    if !launch.needs.is_empty() {
        return Some(
            "This code only works together with other cheats, so it is not added on its own.",
        );
    }
    if cheat_folder(&launch.core).is_none() || platform_id(&entry.system).is_none() {
        return Some("This code is not for a RetroArch core EmuWiz can add cheats to.");
    }
    if !launch.core_options.is_empty() || !launch.memory.is_empty() {
        return Some(
            "This code also needs special emulator settings, which Explore sets for you. Added \
             on its own it may do nothing.",
        );
    }
    None
}

/// Why this code may only go in switched off, if so.
pub fn only_switched_off(entry: &KnownDiscovery) -> Option<&'static str> {
    entry
        .launch
        .as_ref()
        .is_some_and(|launch| launch.cheat_after_boot)
        .then_some(
            "This code stops the game starting if it is on from the beginning, so it can only be \
             added switched off. Switch it on once the game is running.",
        )
}

/// RetroArch's name for the core this code was tested on, if it was.
pub fn tested_core(entry: &KnownDiscovery) -> Option<&'static str> {
    let launch = entry.launch.as_ref()?;
    (entry.tier() == Some(KnownTier::Verified))
        .then(|| cheat_folder(&launch.core))
        .flatten()
}

/// The emulator the player's copy plays in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaysIn {
    /// RetroArch with this core (its file name without `_libretro`), and the
    /// cheat folder of that installation, when it is known.
    Core(String, Option<PathBuf>),
    /// A RetroArch installation other than the one whose cheat file is written.
    OtherRetroArch,
    /// Another emulator, by name.
    Other(String),
    /// Not settled, or not known to EmuWiz.
    NotKnown,
}

/// The characters RetroArch cheat codes are written in, on one line.
fn is_plain_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 400
        && code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '+' | ';' | ':' | '-'))
}

/// What is at the destination now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Now {
    /// No cheat file yet: a new one is made.
    NoFile,
    /// A file with this many cheats, all kept; the code is added to it.
    Kept(usize),
    /// The code is there already, and whether it is on.
    Already { on: bool },
}

/// One checked change, exactly as it will be written.
#[derive(Debug, Clone)]
pub struct CodePlan {
    pub destination: PathBuf,
    pub now: Now,
    /// The cheat's name in RetroArch's list.
    pub name: String,
    /// RetroArch's name for the core the file is read by.
    pub core_folder: &'static str,
    /// It goes in switched on.
    pub enabled: bool,
    /// EmuWiz knows this copy plays in that core.
    pub core_known: bool,
    /// The code is there already and can be switched on (`true`) or off.
    pub switch_to: Option<bool>,
    /// The code is there already and is not switched here; says why.
    pub no_switch: Option<&'static str>,
    cheat_root: PathBuf,
    file_name: String,
    text: String,
    previous_sha256: Option<String>,
    rom_sha1: String,
    emulator: String,
    platform: &'static str,
}

/// The title as a one-line cheat name.
fn cheat_name(title: &str) -> String {
    let name: String = title
        .chars()
        .map(|c| if c == '"' { '\'' } else { c })
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(100)
        .collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        "EmuWiz cheat".into()
    } else {
        name
    }
}

/// One code to write.
struct Cheat<'a> {
    name: String,
    code: &'a str,
    enabled: bool,
}

impl Cheat<'_> {
    /// Its entry at index `i`: the emulator core reads `code`.
    fn text(&self, i: usize) -> String {
        let Self {
            name,
            code,
            enabled,
        } = self;
        format!(
            "cheat{i}_desc = \"{name}\"\ncheat{i}_code = \"{code}\"\ncheat{i}_enable = {enabled}\n"
        )
    }
}

/// The code without spacing and case, for telling two entries apart.
pub(super) fn same_code(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_uppercase)
        .collect()
}

/// Checks the player's file and works out the change. Writes nothing.
///
/// `game` is the plain game file that is checked. `played_as` is the file
/// RetroArch is given when the game is played (the playlist of a game on
/// several discs, otherwise the same file): it names the cheat file.
pub fn plan(
    entry: &KnownDiscovery,
    (game, played_as): (&Path, &Path),
    plays_in: &PlaysIn,
    enabled: bool,
    cheat_root: &Path,
) -> Result<CodePlan, String> {
    if let Some(why) = not_offered(entry) {
        return Err(why.into());
    }
    let (Some(native), Some(launch)) = (entry.native.as_ref(), entry.launch.as_ref()) else {
        return Err("This entry has no code.".into());
    };
    let platform = platform_id(&entry.system).ok_or("This entry's system is not known.")?;
    if let Some(why) = only_switched_off(entry).filter(|_| enabled) {
        return Err(why.into());
    }
    let core = launch.core.trim_end_matches("_libretro");
    let tested = cheat_folder(&launch.core).unwrap_or(core);
    let elsewhere = match plays_in {
        PlaysIn::Core(own, _) if own.trim_end_matches("_libretro") != core => {
            Some(format!("RetroArch's {own} core"))
        }
        PlaysIn::Core(_, Some(folder)) if folder == cheat_root => None,
        PlaysIn::Core(_, Some(_)) | PlaysIn::OtherRetroArch => {
            return Err(
                "This game starts in a different RetroArch installation from the one whose cheat \
                 folder EmuWiz can use, so the cheat was not added: it would do nothing there."
                    .into(),
            );
        }
        PlaysIn::Other(name) => Some(name.clone()),
        PlaysIn::Core(_, None) | PlaysIn::NotKnown => None,
    };
    if let Some(own) = elsewhere {
        return Err(format!(
            "You play this game in {own}, and this code was only tested in RetroArch's {tested} \
             core, so it was not added. Choose the {tested} core for this game first, or use \
             Explore, which brings the right one."
        ));
    }
    let core_folder = cheat_folder_for_exact_game(launch, game).map_err(|why| why.explain())?;
    let file_name = cht_file_name(played_as)?;
    let cheat = Cheat {
        name: cheat_name(&entry.title),
        code: &native.code,
        enabled,
    };
    let found = assess_destination(cheat_root, OsStr::new(core_folder), OsStr::new(&file_name))
        .map_err(|e| format!("RetroArch's cheat folder is not safe to write: {e}"))?;
    let destination = found.proposed_destination.path().to_path_buf();
    let mut name = cheat.name.clone();
    let mut switch_to = None;
    let mut no_switch = None;
    let (now, text, previous_sha256) = match found.destination_state {
        DestinationState::Absent => (
            Now::NoFile,
            format!("cheats = 1\n\n{}", cheat.text(0)),
            None,
        ),
        DestinationState::RegularFile => {
            let bytes = read_cht(&destination)
                .map_err(|e| format!("{} could not be read: {e}", destination.display()))?;
            let (now, mut text) = add_to(&bytes, &cheat).map_err(|why| {
                format!("{} is left exactly as it is: {why}.", destination.display())
            })?;
            if let Now::Already { on } = now {
                match (
                    switched_text(&bytes, &native.code, !on),
                    only_switched_off(entry),
                ) {
                    (Err(why), _) => no_switch = Some(why),
                    (Ok((called, _)), Some(why)) if !on => {
                        name = called;
                        no_switch = Some(why);
                    }
                    (Ok((called, switched)), _) => {
                        name = called;
                        switch_to = Some(!on);
                        text = switched;
                    }
                }
            }
            (now, text, Some(sha_hex(&bytes)))
        }
        other => {
            return Err(format!(
                "{} is not a plain file ({other:?})",
                destination.display()
            ));
        }
    };
    Ok(CodePlan {
        destination,
        now,
        name,
        switch_to,
        no_switch,
        core_folder,
        enabled,
        core_known: matches!(plays_in, PlaysIn::Core(_, Some(_))),
        cheat_root: cheat_root.to_path_buf(),
        file_name,
        text,
        previous_sha256,
        rom_sha1: launch.rom_sha1.trim().to_ascii_lowercase(),
        emulator: format!("retroarch-{core}"),
        platform,
    })
}

/// The file with the code added after everything already in it.
fn add_to(existing: &[u8], cheat: &Cheat<'_>) -> Result<(Now, String), String> {
    let Cheat { name, code, .. } = cheat;
    let old = read_certain(existing)?;
    let text = std::str::from_utf8(existing).map_err(|e| e.to_string())?;
    let wanted = same_code(code);
    if let Some(there) = old
        .entries
        .iter()
        .find(|e| e.code.as_deref().is_some_and(|c| same_code(c) == wanted))
    {
        let on = there.enabled_by_default;
        return Ok((Now::Already { on }, text.to_string()));
    }
    if old
        .entries
        .iter()
        .any(|e| e.description.as_deref().map(fold).as_deref() == Some(fold(name).as_str()))
    {
        return Err(format!("it already has a different cheat named \"{name}\""));
    }
    let count = old.entries.len();
    let merged = append(text, count, 1, |i, _| cheat.text(i))?;
    // It must read back as every old cheat unchanged, then this one, as asked.
    let good = read_certain(merged.as_bytes()).is_ok_and(|new| {
        new.entries.len() == count + 1
            && new.global_fields == old.global_fields
            && new.preserved_comments == old.preserved_comments
            && same_entries(&old.entries, &new.entries)
            && new.entries.last().is_some_and(|e| {
                e.enabled_by_default == cheat.enabled
                    && e.description.as_deref() == Some(name.as_str())
                    && e.code.as_deref() == Some(*code)
            })
    });
    if good {
        Ok((Now::Kept(count), merged))
    } else {
        Err("the updated file could not be checked".into())
    }
}

/// The name of the one cheat with this code, and the file with it on or off.
fn switched_text(existing: &[u8], code: &str, on: bool) -> Result<(String, String), &'static str> {
    const UNSURE: &str = "Its line in the file is not one EmuWiz can change with certainty.";
    let file = read_certain(existing).map_err(|_| UNSURE)?;
    let wanted = same_code(code);
    let mut found = file
        .entries
        .iter()
        .filter(|e| e.code.as_deref().is_some_and(|c| same_code(c) == wanted));
    let (Some(entry), None) = (found.next(), found.next()) else {
        return Err("It is in the file more than once, so EmuWiz does not choose one to switch.");
    };
    let text = native_undo::with_switch(existing, entry.index, on).map_err(|_| UNSURE)?;
    Ok((entry.effective_description(), text))
}

/// Switches the code of `plan`, which is in the file already, on or off, and
/// returns the run its Undo needs. The same checks as [`apply`].
pub fn switch(
    plan: &CodePlan,
    data_dir: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    let (Some(on), Some(previous)) = (plan.switch_to, &plan.previous_sha256) else {
        return Err("This cheat cannot be switched here, so nothing was changed.".into());
    };
    let evidence = format!("switched {}", if on { "on" } else { "off" });
    write(
        plan,
        FileChange::Update(previous.clone()),
        evidence,
        data_dir,
        idle,
    )
}

/// Writes exactly `plan` and returns the run its Undo needs
/// ([`super::native_undo::undo`]). Refused, with nothing changed, when
/// RetroArch is running or the file is no longer the one that was planned on.
pub fn apply(
    plan: &CodePlan,
    data_dir: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    let change = match (&plan.now, &plan.previous_sha256) {
        (Now::NoFile, _) => FileChange::New,
        (Now::Kept(_), Some(previous)) => FileChange::Update(previous.clone()),
        _ => return Err("The code is already in the file, so nothing was changed.".into()),
    };
    let evidence = format!(
        "published code verified for game file sha1 {}",
        plan.rom_sha1
    );
    write(plan, change, evidence, data_dir, idle)
}

/// Asked right after [`apply`] or [`switch`], as Undo does: what to tell the
/// player when RetroArch may have been started meanwhile.
pub fn started_meanwhile(
    plan: &CodePlan,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Option<String> {
    idle(&plan.cheat_root).err().map(|_| {
        "RetroArch may have been started while this was saved. It can write its own version back \
         when it closes, so close it and check the cheat here again before you rely on it."
            .to_string()
    })
}

fn write(
    plan: &CodePlan,
    change: FileChange,
    evidence: String,
    data_dir: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    idle(&plan.cheat_root)?;
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let run_id = format!("cheat-install-{:x}-{}", now.as_nanos(), std::process::id());
    let staged = StagedCht {
        file_name: &plan.file_name,
        destination: &plan.destination,
        text: &plan.text,
        platform: Some(plan.platform),
        emulator: &plan.emulator,
        cheats: 1,
        change,
        game_sha256: None,
        evidence,
    };
    let into = (plan.cheat_root.as_path(), plan.core_folder);
    write_staged(staged, into, data_dir, (&run_id, now.as_secs()), idle)?;
    Ok(run_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cheat_finder::native_undo::{self, UndoState};
    use sha1::{Digest as _, Sha1};

    const CODE: &str = "ATBT-AA5G+A4GA-L5EW";

    struct Bench {
        _dir: tempfile::TempDir,
        game: PathBuf,
        root: PathBuf,
        data: PathBuf,
        file: PathBuf,
    }

    fn bench() -> Bench {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("Ristar (USA, Europe).md");
        std::fs::write(&game, b"a game").unwrap();
        let root = dir.path().join("cheats");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let file = root.join("Genesis Plus GX/Ristar (USA, Europe).cht");
        Bench {
            _dir: dir,
            game,
            root,
            data,
            file,
        }
    }

    fn entry(changes: serde_json::Value) -> KnownDiscovery {
        let sha1: String = Sha1::digest(b"a game")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut json = serde_json::json!({
            "id": "a", "system": "Sega - Mega Drive - Genesis",
            "game": "Ristar (USA, Europe)", "title": "Round \"select\"",
            "tier": "verified",
            "native": {"format": "retroarch_cht", "code": CODE},
            "launch": {"core": "genesis_plus_gx_libretro", "rom_sha1": sha1,
                       "core_sha256": "ab".repeat(32)},
        });
        for (key, value) in changes.as_object().unwrap() {
            json[key] = value.clone();
        }
        serde_json::from_value(json).unwrap()
    }

    fn make(b: &Bench) -> Result<CodePlan, String> {
        ask(b, &entry(serde_json::json!({})), &PlaysIn::NotKnown, false)
    }

    fn ask(
        b: &Bench,
        entry: &KnownDiscovery,
        plays_in: &PlaysIn,
        enabled: bool,
    ) -> Result<CodePlan, String> {
        plan(entry, (&b.game, &b.game), plays_in, enabled, &b.root)
    }

    fn undo(b: &Bench, run: &str) -> Result<String, String> {
        native_undo::undo(&b.data, run, &b.root, &|_| Ok(()))
    }

    #[test]
    fn a_new_file_holds_the_code_switched_off_and_undo_removes_it() {
        let b = bench();
        let p = make(&b).unwrap();
        assert_eq!((&p.now, &p.destination), (&Now::NoFile, &b.file));
        assert!(!b.file.exists(), "a preview writes nothing");
        let run = apply(&p, &b.data, &|_| Ok(())).unwrap();
        let text = std::fs::read_to_string(&b.file).unwrap();
        assert!(
            text.contains(&format!("cheat0_code = \"{CODE}\"")),
            "{text}"
        );
        assert!(text.contains("cheat0_enable = false"), "{text}");
        assert!(text.contains("cheat0_desc = \"Round 'select'\""), "{text}");
        let (records, warnings) = native_undo::records(&b.data);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(records[0].state, UndoState::Available, "{:?}", records[0]);
        undo(&b, &run).unwrap();
        assert!(!b.file.exists());
        assert_eq!(std::fs::read(&b.game).unwrap(), b"a game");
    }

    #[test]
    fn cheats_already_there_are_kept_and_undo_brings_back_the_very_file() {
        let b = bench();
        std::fs::create_dir_all(b.file.parent().unwrap()).unwrap();
        let before = "cheats = 1\r\n\r\ncheat0_desc = \"Mine\"\r\ncheat0_code = \"AAAA-AAAA\"\r\n\
                      cheat0_enable = true\r\n";
        std::fs::write(&b.file, before).unwrap();
        let p = make(&b).unwrap();
        assert_eq!(p.now, Now::Kept(1));
        let run = apply(&p, &b.data, &|_| Ok(())).unwrap();
        let text = std::fs::read_to_string(&b.file).unwrap();
        assert!(text.starts_with("cheats = 2\r\n"), "{text}");
        assert!(text.contains(&before[before.find("cheat0_desc").unwrap()..]));
        assert!(text.contains(&format!("cheat1_code = \"{CODE}\"")));
        // A second time there is nothing to do.
        let again = make(&b).unwrap();
        assert_eq!(again.now, Now::Already { on: false });
        assert!(apply(&again, &b.data, &|_| Ok(())).is_err());
        undo(&b, &run).unwrap();
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), before);
    }

    #[test]
    fn a_file_changed_after_the_preview_is_never_overwritten() {
        let b = bench();
        std::fs::create_dir_all(b.file.parent().unwrap()).unwrap();
        std::fs::write(&b.file, "cheats = 0\n").unwrap();
        let p = make(&b).unwrap();
        std::fs::write(&b.file, "cheats = 0\n# mine\n").unwrap();
        assert!(apply(&p, &b.data, &|_| Ok(())).is_err());
        assert_eq!(
            std::fs::read_to_string(&b.file).unwrap(),
            "cheats = 0\n# mine\n"
        );
        // The same when a file appears where none was.
        let b = bench();
        let p = make(&b).unwrap();
        std::fs::create_dir_all(b.file.parent().unwrap()).unwrap();
        std::fs::write(&b.file, "mine").unwrap();
        assert!(apply(&p, &b.data, &|_| Ok(())).is_err());
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), "mine");
    }

    #[test]
    fn nothing_is_written_while_retroarch_runs_or_for_another_version() {
        let b = bench();
        let p = make(&b).unwrap();
        let running = |_: &Path| Err("RetroArch is running".to_string());
        assert_eq!(
            apply(&p, &b.data, &running).unwrap_err(),
            "RetroArch is running"
        );
        std::fs::write(&b.game, b"another version").unwrap();
        assert!(make(&b).unwrap_err().contains("different version"));
        assert!(!b.file.exists());
    }

    #[test]
    fn a_file_that_cannot_be_read_with_certainty_or_has_the_name_is_left_alone() {
        for text in [
            "#include \"other.cht\"\ncheats = 0\n",
            "cheats = 1\n\ncheat0_desc = \"round 'Select'\"\ncheat0_code = \"BBBB-BBBB\"\n\
             cheat0_enable = false\n",
        ] {
            let b = bench();
            std::fs::create_dir_all(b.file.parent().unwrap()).unwrap();
            std::fs::write(&b.file, text).unwrap();
            assert!(make(&b).unwrap_err().contains("left exactly as it is"));
            assert_eq!(std::fs::read_to_string(&b.file).unwrap(), text);
        }
    }

    #[test]
    fn only_a_tested_code_that_works_on_its_own_is_offered() {
        assert_eq!(not_offered(&entry(serde_json::json!({}))), None);
        for changes in [
            serde_json::json!({"tier": "known_untested"}),
            serde_json::json!({"native": {"format": "zx_poke", "code": "Z 8 1 1 0"}}),
            serde_json::json!({"native": {"format": "retroarch_cht", "code": "A\"\nx = 1"}}),
            serde_json::json!({"launch": {"core": "pcsx2"}}),
            serde_json::json!({"launch": {"core": "parallel_n64_libretro",
                                          "core_options": {"a": "b"}}}),
            serde_json::json!({"launch": null}),
            serde_json::json!({"system": "Some Other System"}),
            serde_json::json!({"launch": {"core": "genesis_plus_gx_libretro",
                                          "needs": ["b"]}}),
        ] {
            let e = entry(changes.clone());
            assert!(not_offered(&e).is_some(), "{changes}");
        }
    }

    /// The installer refuses a record with no known system, so every one a
    /// tested code can come from must have a name there.
    #[test]
    fn a_code_can_be_added_for_every_supported_system() {
        for (system, core, file) in [
            ("Sega - Mega Drive - Genesis", "genesis_plus_gx", "G.md"),
            ("Sega - Game Gear", "genesis_plus_gx", "G.gg"),
            (
                "Sega - Master System - Mark III",
                "genesis_plus_gx",
                "G.sms",
            ),
            ("Nintendo - Game Boy", "gambatte", "G.gb"),
            ("Nintendo - Game Boy Color", "gambatte", "G.gbc"),
            ("Nintendo - Game Boy Advance", "mgba", "G.gba"),
            (
                "Nintendo - Super Nintendo Entertainment System",
                "snes9x",
                "G.sfc",
            ),
            ("Nintendo - Nintendo Entertainment System", "mesen", "G.nes"),
            (
                "Nintendo - Nintendo Entertainment System",
                "fceumm",
                "G.nes",
            ),
            ("Nintendo - Nintendo 64", "parallel_n64", "G.z64"),
            ("Sony - PlayStation", "pcsx_rearmed", "G.chd"),
        ] {
            let mut b = bench();
            b.game = b.game.with_file_name(file);
            // The cores check these two by their first bytes; an NES game's
            // checksum is without its 16-byte header.
            let (head, counted): (&[u8], &[u8]) = match core {
                "fceumm" => (b"NES\x1a\0\0\0\0\0\0\0\0\0\0\0\0", b"a game"),
                "parallel_n64" => (b"", b"\x80\x37\x12\x40a game  "),
                _ => (b"", b"a game"),
            };
            std::fs::write(&b.game, [head, counted].concat()).unwrap();
            let mut e = entry(serde_json::json!({"system": system}));
            let launch = e.launch.as_mut().unwrap();
            launch.core = format!("{core}_libretro");
            launch.rom_sha1 = Sha1::digest(counted)
                .iter()
                .map(|x| format!("{x:02x}"))
                .collect();
            let p = match ask(&b, &e, &PlaysIn::NotKnown, false) {
                Ok(p) => p,
                // A made-up disc has no checksum of its own.
                Err(why) if file.ends_with(".chd") => {
                    assert!(!why.contains("system"), "{why}");
                    continue;
                }
                Err(why) => panic!("{system}: {why}"),
            };
            let run = apply(&p, &b.data, &|_| Ok(())).unwrap_or_else(|e| panic!("{system}: {e}"));
            assert!(p.destination.is_file(), "{system}");
            undo(&b, &run).unwrap();
            assert!(!p.destination.exists(), "{system}");
        }
    }

    #[test]
    fn a_game_on_several_discs_is_named_after_its_playlist() {
        let b = bench();
        let p = plan(
            &entry(serde_json::json!({})),
            (&b.game, Path::new("/games/Ristar.m3u")),
            &PlaysIn::NotKnown,
            false,
            &b.root,
        )
        .unwrap();
        assert!(p.destination.ends_with("Genesis Plus GX/Ristar.cht"));
    }

    #[test]
    fn it_goes_in_switched_on_only_when_asked_and_safe() {
        let b = bench();
        std::fs::create_dir_all(b.file.parent().unwrap()).unwrap();
        std::fs::write(&b.file, "cheats = 0\n").unwrap();
        let e = entry(serde_json::json!({}));
        let run = apply(
            &ask(&b, &e, &PlaysIn::NotKnown, true).unwrap(),
            &b.data,
            &|_| Ok(()),
        )
        .unwrap();
        assert!(
            std::fs::read_to_string(&b.file)
                .unwrap()
                .contains("cheat0_enable = true")
        );
        assert_eq!(make(&b).unwrap().now, Now::Already { on: true });
        undo(&b, &run).unwrap();
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), "cheats = 0\n");

        // One that stops the game starting may only go in switched off.
        let mut late = e;
        late.launch.as_mut().unwrap().cheat_after_boot = true;
        assert!(ask(&b, &late, &PlaysIn::NotKnown, true).is_err());
        assert!(ask(&b, &late, &PlaysIn::NotKnown, false).is_ok());
    }

    /// A cheat in the file already is switched, not added twice. Undo switches it
    /// back, also after RetroArch has written the file its own way.
    #[test]
    fn a_cheat_already_there_is_switched_and_undo_survives_a_rewrite() {
        let b = bench();
        std::fs::create_dir_all(b.file.parent().unwrap()).unwrap();
        let mine = "cheats = 2\n\ncheat0_desc = \"Mine\"\ncheat0_code = \"AAAA-AAAA\"\n\
                    cheat0_enable = false\n\ncheat1_desc = \"My warp\"\n";
        let before = format!("{mine}cheat1_code = \"{CODE}\"\ncheat1_enable = false\n");
        std::fs::write(&b.file, &before).unwrap();
        let p = make(&b).unwrap();
        assert_eq!(
            (&p.now, p.switch_to),
            (&Now::Already { on: false }, Some(true))
        );
        assert_eq!(p.name, "My warp", "the player's own name for it");
        assert!(
            apply(&p, &b.data, &|_| Ok(())).is_err(),
            "never added twice"
        );
        let run = switch(&p, &b.data, &|_| Ok(())).unwrap();
        let on = std::fs::read_to_string(&b.file).unwrap();
        assert_eq!(
            on,
            before.replace("cheat1_enable = false", "cheat1_enable = true")
        );
        assert_eq!(make(&b).unwrap().switch_to, Some(false));

        // RetroArch's own layout, and a cheat the player switched on meanwhile.
        let rewritten = |own: bool| {
            format!(
                "cheat0_code = \"AAAA-AAAA\"\ncheat0_desc = \"Mine\"\ncheat0_enable = \"true\"\n\
                 cheat0_handler = \"0\"\ncheat1_code = \"{CODE}\"\ncheat1_desc = \"My warp\"\n\
                 cheat1_enable = \"{own}\"\ncheat1_handler = \"0\"\ncheats = \"2\"\n"
            )
        };
        std::fs::write(&b.file, rewritten(true)).unwrap();
        let record = native_undo::records(&b.data).0.remove(0);
        assert_eq!(
            (record.state, record.switched),
            (UndoState::Available, Some(true))
        );
        let said = undo(&b, &run).unwrap();
        assert!(said.contains("switched off again"), "{said}");
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), rewritten(false));
        let records = native_undo::records(&b.data).0;
        let first = records.iter().find(|r| r.run_id == run).unwrap();
        assert_eq!(first.state, UndoState::AlreadyUndone, "{first:?}");
    }

    /// Switched back by the player, or there twice: nothing is guessed.
    #[test]
    fn a_switch_is_not_undone_or_offered_when_it_is_not_certain() {
        let b = bench();
        std::fs::create_dir_all(b.file.parent().unwrap()).unwrap();
        let one = |i: u32, on: bool| {
            format!(
                "cheat{i}_desc = \"W{i}\"\ncheat{i}_code = \"{CODE}\"\ncheat{i}_enable = {on}\n"
            )
        };
        std::fs::write(&b.file, format!("cheats = 1\n{}", one(0, false))).unwrap();
        let run = switch(&make(&b).unwrap(), &b.data, &|_| Ok(())).unwrap();
        let back = format!("cheats = 1\n# played\n{}", one(0, false));
        std::fs::write(&b.file, &back).unwrap();
        assert_eq!(
            native_undo::records(&b.data).0[0].state,
            UndoState::NothingToUndo
        );
        assert!(undo(&b, &run).is_err());
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), back);

        let twice = format!("cheats = 2\n{}{}", one(0, false), one(1, true));
        std::fs::write(&b.file, &twice).unwrap();
        let p = make(&b).unwrap();
        assert_eq!(p.switch_to, None);
        assert!(p.no_switch.unwrap().contains("more than once"));
        assert!(switch(&p, &b.data, &|_| Ok(())).is_err());
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), twice);

        // One that stops the game starting can be switched off, never on.
        let mut late = entry(serde_json::json!({}));
        late.launch.as_mut().unwrap().cheat_after_boot = true;
        for (on, offered) in [(false, None), (true, Some(false))] {
            std::fs::write(&b.file, format!("cheats = 1\n{}", one(0, on))).unwrap();
            let p = ask(&b, &late, &PlaysIn::NotKnown, false).unwrap();
            assert_eq!(p.switch_to, offered);
        }
    }

    /// On, off, played, then both undone: each stays undone, and what the player
    /// switches afterwards is theirs.
    #[test]
    fn an_undone_switch_never_comes_back_as_undoable() {
        let b = bench();
        std::fs::create_dir_all(b.file.parent().unwrap()).unwrap();
        // As RetroArch writes it, so every play changes the bytes only here.
        let played = |on: bool, times: usize| {
            format!(
                "cheat0_code = \"{CODE}\"\ncheat0_desc = \"Mine\"\ncheat0_enable = \"{on}\"\n\
                 cheats = \"1\"\n{}",
                "\n".repeat(times)
            )
        };
        std::fs::write(&b.file, played(false, 0)).unwrap();
        let on = switch(&make(&b).unwrap(), &b.data, &|_| Ok(())).unwrap();
        let off = switch(&make(&b).unwrap(), &b.data, &|_| Ok(())).unwrap();
        std::fs::write(&b.file, played(false, 1)).unwrap();
        undo(&b, &off).unwrap();
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), played(true, 1));
        undo(&b, &on).unwrap();
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), played(false, 1));
        for now in [played(false, 1), played(true, 1), played(true, 2)] {
            std::fs::write(&b.file, &now).unwrap();
            for run in [&on, &off] {
                let records = native_undo::records(&b.data).0;
                let record = records.iter().find(|r| r.run_id == *run).unwrap();
                assert_eq!(record.state, UndoState::AlreadyUndone, "{record:?}");
                assert!(undo(&b, run).is_err());
            }
            assert_eq!(std::fs::read_to_string(&b.file).unwrap(), now);
        }
    }

    /// The player edited the added cheat itself: their edit is not thrown away.
    /// Undo says so and names the copy from before.
    #[test]
    fn an_edited_cheat_is_left_alone_and_the_backup_is_named() {
        let b = bench();
        std::fs::create_dir_all(b.file.parent().unwrap()).unwrap();
        let before = "cheats = 1\ncheat0_desc = \"Mine\"\ncheat0_code = \"AAAA-AAAA\"\n\
                      cheat0_enable = false\n";
        std::fs::write(&b.file, before).unwrap();
        let run = apply(&make(&b).unwrap(), &b.data, &|_| Ok(())).unwrap();
        let edited = std::fs::read_to_string(&b.file)
            .unwrap()
            .replace(CODE, "BBBB-BBBB");
        std::fs::write(&b.file, &edited).unwrap();
        let record = native_undo::records(&b.data).0.remove(0);
        assert_eq!(record.state, UndoState::Refused);
        let named = record.why.last().unwrap();
        let backup = named.split_once("yourself: ").unwrap().1;
        assert_eq!(std::fs::read_to_string(backup).unwrap(), before);
        assert!(undo(&b, &run).is_err());
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), edited);
        // An altered backup is not called the file from before.
        std::fs::write(backup, "altered").unwrap();
        let record = native_undo::records(&b.data).0.remove(0);
        let named = record.why.last().unwrap();
        assert!(named.contains("could not confirm"), "{record:?}");
        assert!(!record.why.iter().any(|w| w.contains("The file as it was")));
    }

    /// A switch asks twice whether RetroArch is closed, and writes only to the
    /// file that was shown. "Cannot tell" counts as not closed.
    #[test]
    fn a_switch_is_refused_unless_retroarch_is_closed_and_the_file_unchanged() {
        let b = bench();
        std::fs::create_dir_all(b.file.parent().unwrap()).unwrap();
        let before = format!(
            "cheats = 1\ncheat0_desc = \"Mine\"\ncheat0_code = \"{CODE}\"\ncheat0_enable = false\n"
        );
        std::fs::write(&b.file, &before).unwrap();
        let p = make(&b).unwrap();
        for why in ["RetroArch is running", "EmuWiz cannot tell"] {
            for seen_at in [1, 2] {
                let asked = std::cell::Cell::new(0);
                let no = switch(&p, &b.data, &|_| {
                    asked.set(asked.get() + 1);
                    if asked.get() >= seen_at {
                        Err(why.into())
                    } else {
                        Ok(())
                    }
                })
                .unwrap_err();
                assert!(no.contains(why), "{no}");
                assert_eq!(asked.get(), seen_at);
                assert_eq!(std::fs::read_to_string(&b.file).unwrap(), before);
            }
        }
        let changed = format!("{before}# mine\n");
        std::fs::write(&b.file, &changed).unwrap();
        assert!(switch(&p, &b.data, &|_| Ok(())).is_err());
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), changed);

        // Started only afterwards: done, and said.
        let p = make(&b).unwrap();
        let run = switch(&p, &b.data, &|_| Ok(())).unwrap();
        assert_eq!(started_meanwhile(&p, &|_| Ok(())), None);
        assert!(started_meanwhile(&p, &|_| Err("running".into())).is_some());
        // Undo with another cheat folder changes nothing in either.
        let on = std::fs::read_to_string(&b.file).unwrap();
        let other = b.root.with_file_name("other-cheats");
        std::fs::create_dir(&other).unwrap();
        assert!(native_undo::undo(&b.data, &run, &other, &|_| Ok(())).is_err());
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), on);
        assert_eq!(std::fs::read_dir(&other).unwrap().count(), 0);
        undo(&b, &run).unwrap();
        assert_eq!(std::fs::read_to_string(&b.file).unwrap(), changed);
    }

    /// Compound codes work only whole, so they are written exactly.
    #[test]
    fn a_compound_code_is_written_character_for_character() {
        for code in [
            "D001E0D0+0004+800B9D00+0101",
            "8018edef 0002+8018EDF1 0003",
            "030-4EB-E6A;C53-D8F-2AC",
        ] {
            let b = bench();
            let e = entry(serde_json::json!({
                "native": {"format": "retroarch_cht", "code": code}
            }));
            let p = ask(&b, &e, &PlaysIn::NotKnown, false).unwrap();
            apply(&p, &b.data, &|_| Ok(())).unwrap();
            let text = std::fs::read(&b.file).unwrap();
            let file = read_certain(&text).unwrap();
            assert_eq!(file.entries.len(), 1);
            assert_eq!(file.entries[0].code.as_deref(), Some(code));
        }
        // A cheat file holds one line per code: joining the lines would be a
        // guess, so such a code is not added.
        let e = entry(serde_json::json!({
            "native": {"format": "retroarch_cht", "code": "D001E0D0 0004\n800B9D00 0101"}
        }));
        assert!(not_offered(&e).is_some());
    }

    #[test]
    fn it_is_added_only_where_the_game_plays_in_the_tested_core() {
        let b = bench();
        let e = entry(serde_json::json!({}));
        let core = |folder| PlaysIn::Core("genesis_plus_gx".into(), folder);
        let own = core(Some(b.root.clone()));
        assert!(ask(&b, &e, &own, false).unwrap().core_known);
        for unknown in [core(None), PlaysIn::NotKnown] {
            assert!(!ask(&b, &e, &unknown, false).unwrap().core_known);
        }
        for other in [
            PlaysIn::Core("picodrive".into(), Some(b.root.clone())),
            PlaysIn::Other("BlastEm".into()),
        ] {
            let why = ask(&b, &e, &other, false).unwrap_err();
            assert!(why.contains("only tested in RetroArch's Genesis Plus GX"));
        }
        for other in [PlaysIn::OtherRetroArch, core(Some("/other/cheats".into()))] {
            let why = ask(&b, &e, &other, false).unwrap_err();
            assert!(why.contains("different RetroArch installation"), "{why}");
        }
    }
}
