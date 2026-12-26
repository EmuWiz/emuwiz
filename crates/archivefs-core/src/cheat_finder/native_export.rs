//! EXCALIBUR W8 (design rev 3 §10): saved Game Boy cheats as a native
//! RetroArch cheat file (`.cht`, handler 1, "set to value", one byte),
//! written only through the existing cheat installer
//! ([`crate::patch_manager::execute_cheat_install_run`]: destination
//! safety, never replacing a file, journal, backup, rollback).
//!
//! Measured on the installed RetroArch and gambatte (2026-11-28, scratch):
//! - RetroArch loads `<cheat_database_path>/Gambatte/<content name>.cht`
//!   by itself when the game starts;
//! - a handler-1 address is an offset from 0xC000 (0x0FE1 changed 0xCFE1,
//!   0x00FE changed 0xC0FE; an absolute 0xCFD0 changed nothing);
//! - a cheat marked enabled in the file was applied even with
//!   `apply_cheats_after_load` off. So every exported cheat is written
//!   turned off; the person turns it on in RetroArch (Quick Menu > Cheats).
//!
//! Owner 2026-11-28: only verified freeze cheats are exported. A RetroArch
//! "set to value" cheat writes its value every frame while it is on, so a
//! set-once cheat would silently become a freeze nobody tested; it is
//! listed as not exported, with the reason, and stays usable in EmuWiz.
//!
//! W8.1 (owner 2026-11-28): an existing file can be added to. The merged
//! text is the existing bytes with only the `cheats` count changed and the
//! new cheats (off) appended, so every cheat already there keeps its
//! settings; anything that cannot be read with certainty is refused. The
//! write is the installer's own replace path (exact backup, atomic
//! exchange, journal, hash re-check). RetroArch rewrites the file when it
//! closes (measured), so it is read in RetroArch's layout too.
//!
//! Stage A (2026-12-01): the CORE_RAM machines too ([`RULES`]). Measured with
//! RetroArch 1.21.0 and self-made games, all seven rows: the folder is the
//! core's own library name, and a handler-1 address is RetroArch's offset of
//! the byte ([`core_ram::Binding::wire`]). A cheat is exported only for the
//! exact core file it was verified on, which is the measured one.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::cheat_store::{KIND_FREEZE, KIND_SET_ONCE, SavedCheat, Stage};
use super::core_ram::{self, ContentRule};
use super::write::write_allowlist;
use crate::emulator_environment::{EncodedPath, HostReadOnlyFilesystem};
use crate::patch_manager::{
    CheatAvailabilityEntry, CheatCatalogueFormat, CheatGameMatch, CheatGameRecord,
    CheatInstallOptions, CheatInstallRunOutcome, CheatInstalledState, CheatMatchConfidence,
    CheatMatchEvidence, CheatStagingAction, CheatStagingPlan, ChtDocument, ChtEntry,
    ChtEntryWarningKind, DestinationState, MAX_CHT_FILE_BYTES, assess_destination,
    execute_cheat_install_run, parse_cht_bytes,
};

/// The original Game Boy on gambatte.
pub const GAME_BOY_PROFILE: &str = "game-boy-gambatte";
/// RetroArch's per-core cheat folder for gambatte (its library name),
/// measured to be loaded by itself.
pub const GAMBATTE_CHEAT_FOLDER: &str = "Gambatte";
/// RetroArch core file stem of gambatte.
pub const GAMBATTE_CORE_STEM: &str = "gambatte";
/// Handler-1 addresses on gambatte count from here (measured).
pub const GAME_BOY_CHEAT_BASE: u32 = 0xC000;

/// One machine whose cheats can be exported.
#[derive(Debug, PartialEq, Eq)]
pub struct ExportRule {
    pub profile: &'static str,
    /// RetroArch's per-core cheat folder (the core's library name, measured).
    pub folder: &'static str,
    /// RetroArch's core file stem, without `_libretro`.
    pub core_stem: &'static str,
    platform: &'static str,
    emulator: &'static str,
}

const fn rule(
    profile: &'static str,
    folder: &'static str,
    core_stem: &'static str,
    platform: &'static str,
    emulator: &'static str,
) -> ExportRule {
    ExportRule {
        profile,
        folder,
        core_stem,
        platform,
        emulator,
    }
}

/// Every machine whose cheats can be exported (all measured).
pub const RULES: &[ExportRule] = &[
    rule(
        GAME_BOY_PROFILE,
        GAMBATTE_CHEAT_FOLDER,
        GAMBATTE_CORE_STEM,
        "gb",
        "retroarch-gambatte",
    ),
    rule(
        "mega-drive-genesis-plus-gx",
        "Genesis Plus GX",
        "genesis_plus_gx",
        "megadrive",
        "retroarch-genesis-plus-gx",
    ),
    rule(
        "mega-drive-picodrive",
        "PicoDrive",
        "picodrive",
        "megadrive",
        "retroarch-picodrive",
    ),
    rule(
        "snes-snes9x",
        "Snes9x",
        "snes9x",
        "snes",
        "retroarch-snes9x",
    ),
    rule(
        "pc-engine-mednafen-pce",
        "Beetle PCE",
        "mednafen_pce",
        "pcengine",
        "retroarch-mednafen-pce",
    ),
    rule(
        "pc-engine-mednafen-pce-fast",
        "Mednafen PCE Fast",
        "mednafen_pce_fast",
        "pcengine",
        "retroarch-mednafen-pce-fast",
    ),
    rule(
        "master-system-genesis-plus-gx",
        "Genesis Plus GX",
        "genesis_plus_gx",
        "mastersystem",
        "retroarch-genesis-plus-gx",
    ),
    rule(
        "game-gear-genesis-plus-gx",
        "Genesis Plus GX",
        "genesis_plus_gx",
        "gamegear",
        "retroarch-genesis-plus-gx",
    ),
    // CALIBURN 2026-12-02, RetroArch 1.21.0: entries measured held in Super
    // Mario 64 (runs cht-n64a/b: 16- and 32-bit, both byte orders) and New
    // Super Mario Bros. (cht-nds*: byte and 32-bit).
    rule(
        "nintendo-64-parallel-n64",
        "ParaLLEl N64",
        "parallel_n64",
        "n64",
        "retroarch-parallel-n64",
    ),
    rule(
        "nintendo-ds-melonds",
        "melonDS",
        "melonds",
        "nds",
        "retroarch-melonds",
    ),
    // EXCALIBUR 2026-12-13, RetroArch 1.21.0: one entry on each core held a
    // value against a change and let it go when switched off.
    rule(
        "commodore-64-vice-x64sc",
        "VICE x64sc",
        "vice_x64sc",
        "c64",
        "retroarch-vice-x64sc",
    ),
    rule(
        "amstrad-cpc-cap32",
        "cap32",
        "cap32",
        "amstradcpc",
        "retroarch-cap32",
    ),
    rule("msx-fmsx", "fMSX", "fmsx", "msx", "retroarch-fmsx"),
    rule(
        "atari-8bit-atari800",
        "Atari800",
        "atari800",
        "atari800",
        "retroarch-atari800",
    ),
];

/// Stage B: some machine's cheats can be used with this RetroArch core.
pub fn has_rule_for_core(core_stem: &str) -> bool {
    RULES.iter().any(|r| r.core_stem == core_stem)
}

/// The export rule of a profile; `None`: its cheats are not exported.
pub fn rule_for(profile: &str) -> Option<&'static ExportRule> {
    RULES.iter().find(|r| r.profile == profile)
}

impl ExportRule {
    /// A handler-1 address, or `None` outside the machine's writable memory.
    fn cht_address(&self, address: u32) -> Option<u32> {
        self.cht_address_in(address, Use::Folder)
    }

    /// [`Self::cht_address`] for one use: Play with cheats may also place an
    /// original Game Boy game's work RAM bank 1 cheat ([`Use::Play`]); the
    /// launch writes it turned off and turns it on only after its own
    /// memory-map check (`launch::cheat_runtime_retroarch::gb_bank1`).
    fn cht_address_in(&self, address: u32, to: Use) -> Option<u32> {
        let inside = write_allowlist(self.profile)
            .iter()
            .any(|s| s.start <= address && u64::from(address) < s.end);
        // An exported cheat runs in normal play, where the finder's Game Boy
        // checks (hardware pin, measured map) are not made: work RAM bank 1
        // stays a finder-only place.
        let bank1 = self.profile == "game-boy-gambatte"
            && super::write::GAME_BOY_WRAM1.contains(&super::write::Span::of(address, 1));
        if !inside || (bank1 && to == Use::Folder) {
            return None;
        }
        match core_ram::binding(self.profile) {
            Some(b) => b.wire(u64::from(address)),
            None => address.checked_sub(GAME_BOY_CHEAT_BASE),
        }
    }

    /// The game file is one whose cheats may be exported: what may be changed
    /// here ([`ContentRule`]; the Game Boy rule needs only the header).
    pub fn allows(&self, content: &Path) -> bool {
        use std::io::Read;
        const LIMIT: u64 = 8 * 1024 * 1024;
        let rule: Option<ContentRule> = core_ram::binding(self.profile).map(|b| b.content);
        // N64 and DS cartridges (up to 64 and 512 MiB) are judged by their
        // header and real size; the whole image is never read (Codex, #633).
        if let Some((rule, need)) = rule.and_then(|r| Some((r, r.header_len()?))) {
            let mut header = Vec::new();
            return std::fs::File::open(content)
                .and_then(|f| {
                    let size = f.metadata()?.len();
                    f.take(need as u64).read_to_end(&mut header)?;
                    Ok(size)
                })
                .is_ok_and(|size| rule.allows_header(&header, size));
        }
        let mut bytes = Vec::new();
        let read = std::fs::File::open(content)
            .and_then(|f| f.take(LIMIT + 1).read_to_end(&mut bytes))
            .is_ok();
        read && match rule {
            Some(rule) => bytes.len() as u64 <= LIMIT && rule.allows(content, &bytes),
            None => super::write::content_is_original_game_boy(&bytes),
        }
    }
}

/// How the install records name these exports (History & Undo).
pub const CATALOGUE_SOURCE: &str = "emuwiz-cheat-finder";

/// Why a set-once cheat is not exported (shown on the page and the CLI).
pub const SET_ONCE_REASON: &str = "it changes the value once. RetroArch's cheat files have no \
     \"once\": a RetroArch cheat writes its value every frame while it is on, so it would \
     become a freeze that was never tested. It stays usable here in EmuWiz";

/// Where RetroArch keeps cheat files and which core it loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetroArchTarget {
    /// The profile's `cheat_database_path`.
    pub cheat_root: PathBuf,
    /// RetroArch's own core file for the machine, when found.
    pub core_file: Option<PathBuf>,
    /// Every core of this RetroArch: its file name without `_libretro`, and
    /// the file.
    pub cores: Vec<(String, PathBuf)>,
    /// The machine.
    pub rule: &'static ExportRule,
    /// Whether RetroArch switches on a game's enabled cheats by itself when
    /// the game starts (its own setting, only read); `None` when not known.
    pub applies_on_load: Option<bool>,
}

/// The name an installed core gives itself, which RetroArch uses for the core's
/// cheat folder. Asked from the core in the isolated probe: the `.info` file,
/// the file name and even which core the file really is can all differ (some
/// packages install one core under the file name of another).
pub fn core_own_name(
    core_file: &Path,
    probe: &dyn crate::launch::libretro_probe::ProbeLauncher,
) -> Result<String, String> {
    use crate::launch::libretro_probe::{ProbeError, probe_core_library_name};
    let shown = core_file.file_name().unwrap_or_default().to_string_lossy();
    let (file, helper) = (core_file.to_path_buf(), Helper(probe.child()));
    let asked = in_time(ASK_TIME, move || {
        // Packages link one core file to another; the probe takes no links.
        let real = std::fs::canonicalize(file)?;
        // Asked once for each core file as it is on disk; a failure is asked again.
        type Asked = std::collections::HashMap<(PathBuf, u64, i64, i64, u64), String>;
        static ASKED: std::sync::LazyLock<std::sync::Mutex<Asked>> =
            std::sync::LazyLock::new(Default::default);
        let key = std::fs::metadata(&real).ok().map(|m| {
            use std::os::unix::fs::MetadataExt;
            (real.clone(), m.ino(), m.ctime(), m.ctime_nsec(), m.len())
        });
        let known = key
            .as_ref()
            .and_then(|key| ASKED.lock().ok()?.get(key).cloned());
        if let Some(name) = known {
            return Ok(Ok(name));
        }
        let name = probe_core_library_name(&real, &helper).map(|found| found.library_name);
        if let (Some(key), Ok(name), Ok(mut asked)) = (key, &name, ASKED.lock()) {
            asked.insert(key, name.clone());
        }
        Ok::<_, std::io::Error>(name)
    });
    match asked {
        Ok(Ok(Ok(name))) => Ok(name),
        Ok(Err(why)) => Err(format!("RetroArch's {shown} could not be read: {why}")),
        Ok(Ok(Err(ProbeError::IsolationUnavailable(why)))) => Err(format!(
            "{ISOLATION_MISSING} Nothing was changed. (Core: {shown}. Details: {why}.)"
        )),
        Ok(Ok(Err(why))) => Err(format!(
            "EmuWiz could not ask RetroArch's {shown} which cheat folder it uses, so nothing was \
             changed ({why:?})."
        )),
        Err(why) => Err(why.said(&format!("RetroArch's {shown}"))),
    }
}

/// Why a cheat is refused where the locked-down helper cannot run.
const ISOLATION_MISSING: &str = "RetroArch names its cheat folder after the core, and EmuWiz only \
     asks a core for its name inside a locked-down helper. This computer does not offer the \
     protection that needs (Linux Landlock, in the system's kernel), so EmuWiz cannot tell which \
     folder is right.";

/// Program, arguments and environment of the helper.
type HelperStart = (PathBuf, Vec<String>, Vec<(String, String)>);

/// How to start the helper, worked out before the core's drive is touched.
struct Helper(std::io::Result<HelperStart>);

impl crate::launch::libretro_probe::ProbeLauncher for Helper {
    fn child(&self) -> std::io::Result<HelperStart> {
        match &self.0 {
            Ok(child) => Ok(child.clone()),
            Err(e) => Err(std::io::Error::other(e.to_string())),
        }
    }
}

/// The helper itself ends after 5 seconds; the rest is for a slow drive.
const ASK_TIME: std::time::Duration = std::time::Duration::from_secs(15);
/// For finding RetroArch's setup and cores, which looks in several folders.
const FIND_TIME: std::time::Duration = std::time::Duration::from_secs(30);
/// Questions that may be open at once, those stuck on a drive included.
const MAX_ASKING: usize = 4;
static ASKING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Why a question got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoAnswer {
    /// Not within the limit.
    Late,
    /// Not asked: too many earlier ones are still stuck, on whatever drive.
    Busy,
}

impl NoAnswer {
    fn said(self, what: &str) -> String {
        match self {
            Self::Late => format!(
                "The drive with {what} is not answering, so EmuWiz could not check which cheat \
                 folder to use. Nothing was changed. Reconnect the drive, then try again."
            ),
            Self::Busy => "EmuWiz is still waiting for a drive that did not answer earlier, so it \
                 could not check which cheat folder to use. Nothing was changed. Check that your \
                 drives are connected, then try again or restart EmuWiz."
                .into(),
        }
    }
}

/// Runs `work` on its own thread and waits no longer than `limit`.
fn in_time<T: Send + 'static>(
    limit: std::time::Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, NoAnswer> {
    use std::sync::atomic::Ordering::SeqCst;
    struct Asking;
    impl Drop for Asking {
        fn drop(&mut self) {
            ASKING.fetch_sub(1, SeqCst);
        }
    }
    let before = ASKING.fetch_add(1, SeqCst);
    let asking = Asking;
    if before >= MAX_ASKING {
        return Err(NoAnswer::Busy);
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let answer = work();
        drop(asking);
        let _ = sender.send(answer);
    });
    receiver.recv_timeout(limit).map_err(|_| NoAnswer::Late)
}

/// Refuses a core that does not read `folder`.
pub fn core_reads_folder(
    core_file: &Path,
    folder: &str,
    probe: &dyn crate::launch::libretro_probe::ProbeLauncher,
) -> Result<(), String> {
    let own = core_own_name(core_file, probe)?;
    if own == folder {
        return Ok(());
    }
    Err(format!(
        "The {} in your RetroArch calls itself {own}, not {folder}: it is another core, or a \
         version with a new name. This cheat was tested in {folder}, and RetroArch would not read \
         it from that core's folder, so nothing was changed.",
        core_file.file_name().unwrap_or_default().to_string_lossy()
    ))
}

/// [`discover_target`], with the core asked whether it reads the rule's folder.
pub fn discover_checked_target(rule: &'static ExportRule) -> Result<RetroArchTarget, String> {
    let target = discover_target(rule)?;
    if let Some(core) = &target.core_file {
        core_reads_folder(
            core,
            rule.folder,
            &crate::launch::libretro_probe::CurrentExecutableLauncher,
        )?;
    }
    Ok(target)
}

/// Core files that are links to another file. RetroArch loads them like any
/// other core, but the shared discovery leaves them out; here they are needed,
/// because such a core is often not the one its file name says.
fn linked_cores(folder: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let stem = name.strip_suffix("_libretro.so")?.to_string();
            Some((stem, entry.path()))
        })
        .collect();
    found.sort();
    found
}

/// The one RetroArch setup EmuWiz can use (the same discovery and choice as
/// the RetroArch cheat setup); refused when there is none or more than one, and
/// when a drive does not answer in time.
pub fn discover_target(rule: &'static ExportRule) -> Result<RetroArchTarget, String> {
    in_time(FIND_TIME, move || find_target(rule))
        .unwrap_or_else(|why| Err(why.said("RetroArch's folders")))
}

/// Which RetroArch and core play a game, as the page shows them.
#[derive(Debug, Clone)]
pub struct PlayedWith {
    pub profile: crate::emulator_environment::retroarch::ProfileRef,
    /// The settings file shown for it, when known.
    pub configuration: Option<PathBuf>,
    pub core_stem: String,
    pub content: PathBuf,
}

/// Looks at the cheat file RetroArch itself opens for a game: in the cheat
/// folder of exactly the RetroArch it is played with, below the name its core
/// gives itself. `None` when there is no such file. Changes nothing, and never
/// picks between two answers. `own_name` asks the core ([`core_own_name`]).
/// Call it from a worker: it can take seconds.
pub fn look_at_file_in_use<T: Send + 'static>(
    with: PlayedWith,
    environment: crate::emulator_environment::retroarch::DiscoveryEnvironment,
    own_name: &dyn Fn(&Path) -> Result<String, String>,
    look: impl FnOnce(&Path) -> T + Send + 'static,
) -> Result<Option<T>, String> {
    let file_name = cht_file_name(&with.content)?;
    let (root, core) = in_time(FIND_TIME, move || cheat_root_and_core(&with, &environment))
        .unwrap_or_else(|why| Err(why.said("RetroArch's folders")))?;
    let own = own_name(&core)?;
    if own.is_empty() || own == "." || own == ".." || own.contains('/') {
        return Err("The core's name cannot be used as a folder name.".into());
    }
    in_time(FIND_TIME, move || {
        if !root.is_dir() {
            return Err(format!(
                "RetroArch's cheat folder ({}) is not there, so there was nothing to look at.",
                root.display()
            ));
        }
        let file = root.join(own).join(file_name);
        match std::fs::symlink_metadata(&file) {
            Ok(_) => Ok(Some(look(&file))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("RetroArch's cheat file could not be read: {e}")),
        }
    })
    .unwrap_or_else(|why| Err(why.said("RetroArch's cheat folder")))
}

fn cheat_root_and_core(
    with: &PlayedWith,
    environment: &crate::emulator_environment::retroarch::DiscoveryEnvironment,
) -> Result<(PathBuf, PathBuf), String> {
    use crate::emulator_environment::retroarch::{PathPurpose, discover_retroarch_environment};
    let report = discover_retroarch_environment(&HostReadOnlyFilesystem, environment)
        .map_err(|_| "RetroArch could not be found.".to_string())?;
    let usable = |path: &EncodedPath| (!path.lossy).then(|| PathBuf::from(&path.display));
    let mut found: Vec<(PathBuf, PathBuf)> = Vec::new();
    for profile in report.profiles.iter().filter(|p| {
        p.profile_kind == with.profile.profile_kind
            && p.scope == with.profile.scope
            && (with.configuration.is_none() || with.configuration == usable(&p.config_file.path))
    }) {
        let folder = |purpose| {
            (profile.paths.iter())
                .find(|path| path.purpose == purpose)
                .and_then(|path| path.resolved_path.as_ref())
                .and_then(usable)
        };
        let core = (profile.cores.iter())
            .filter(|core| core.core_stem == with.core_stem)
            .find_map(|core| usable(&core.full_path))
            .or_else(|| {
                (linked_cores(&folder(PathPurpose::Cores)?).into_iter())
                    .find(|(stem, _)| *stem == with.core_stem)
                    .map(|(_, file)| file)
            });
        if let (Some(root), Some(core)) = (folder(PathPurpose::Cheats), core)
            && !found.contains(&(root.clone(), core.clone()))
        {
            found.push((root, core));
        }
    }
    match <[_; 1]>::try_from(found) {
        Ok([one]) => Ok(one),
        Err(none) if none.is_empty() => {
            Err("EmuWiz cannot tell which cheat folder this RetroArch uses for this game.".into())
        }
        Err(_) => Err(
            "More than one RetroArch setup fits this game, so EmuWiz cannot tell which cheat \
             folder is used."
                .into(),
        ),
    }
}

/// The settings file of the one RetroArch there is to use, found again now
/// with the saved choice; refused when there is none or more than one.
pub fn only_retroarch() -> Result<PathBuf, String> {
    in_time(FIND_TIME, || {
        let (_, profile) = find_profile()?;
        (!profile.configuration_path.lossy)
            .then(|| PathBuf::from(&profile.configuration_path.display))
            .ok_or_else(|| "RetroArch's settings file has a name EmuWiz cannot use.".into())
    })
    .unwrap_or_else(|why| Err(why.said("RetroArch's folders")))
}

fn find_profile() -> Result<
    (
        crate::patch_manager::RetroArchCheatSetupDiscovery,
        crate::patch_manager::RetroArchCheatSetupProfile,
    ),
    String,
> {
    use crate::emulator_environment::retroarch::DiscoveryEnvironment;
    use crate::patch_manager::{
        discover_retroarch_cheat_setup_profiles, resolve_retroarch_cheat_setup_profile,
    };
    let environment = DiscoveryEnvironment::from_process_environment();
    let discovery =
        discover_retroarch_cheat_setup_profiles(&HostReadOnlyFilesystem, &environment, None)
            .map_err(|e| format!("RetroArch could not be found: {}", e.detail))?;
    let profile = resolve_retroarch_cheat_setup_profile(&discovery, None).map_err(|e| {
        match e.code.as_str() {
            "no_eligible_profiles" => {
                "EmuWiz found no RetroArch it can add cheats to. Install RetroArch, or start it \
                 once if it is new. If you already use it, check that its cheat folder is set \
                 and exists (Settings, Directory). Then try again."
                    .to_string()
            }
            "profile_selection_required" => {
                "You have more than one RetroArch, and EmuWiz cannot tell which one you play \
                 this in, so nothing was changed. Open Emulators, choose RetroArch, pick the one \
                 you use, then try again."
                    .to_string()
            }
            _ => format!("This RetroArch cannot be used: {}", e.detail),
        }
    })?;
    Ok((discovery, profile))
}

fn find_target(rule: &'static ExportRule) -> Result<RetroArchTarget, String> {
    let (discovery, profile) = find_profile()?;
    let root = profile
        .cheat_destination_root
        .as_ref()
        .filter(|p| !p.lossy)
        .ok_or("RetroArch's cheat folder is not known")?;
    let index = discovery
        .profiles
        .iter()
        .position(|p| p.profile_id == profile.profile_id)
        .ok_or("RetroArch's setup could not be matched to its cores")?;
    let mut cores: Vec<(String, PathBuf)> = discovery
        .environment
        .profiles
        .get(index)
        .into_iter()
        .flat_map(|p| &p.cores)
        .filter(|c| !c.full_path.lossy)
        .map(|c| (c.core_stem.clone(), PathBuf::from(&c.full_path.display)))
        .collect();
    let folder = discovery
        .environment
        .profiles
        .get(index)
        .into_iter()
        .flat_map(|p| &p.paths)
        .filter(|p| p.purpose == crate::emulator_environment::retroarch::PathPurpose::Cores)
        .find_map(|p| p.resolved_path.as_ref().filter(|path| !path.lossy));
    if let Some(folder) = folder {
        cores.extend(linked_cores(Path::new(&folder.display)));
    }
    let core_file = cores
        .iter()
        .find(|(stem, _)| stem == rule.core_stem)
        .map(|(_, file)| file.clone());
    Ok(RetroArchTarget {
        cheat_root: PathBuf::from(&root.display),
        core_file,
        cores,
        rule,
        applies_on_load: Some(&profile.configuration_path)
            .filter(|path| !path.lossy)
            .and_then(|path| {
                crate::patch_manager::read_config_bool(
                    Path::new(&path.display),
                    None,
                    "apply_cheats_after_load",
                )
            }),
    })
}

/// Which saved cheats go into the file, and why each other one does not.
#[derive(Debug, Clone, Default)]
pub struct Chosen {
    pub included: Vec<SavedCheat>,
    pub left_out: Vec<(SavedCheat, String)>,
}

/// One RetroArch handler-1 entry ("set to value", written every frame
/// while on): RetroArch's offset, its size code (3/4/5 = 8/16/32-bit), its
/// byte order and the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChtWrite {
    pub address: u32,
    pub size: u8,
    pub big_endian: bool,
    pub value: u32,
}

/// CALIBURN: the handler-1 entries of saved cheat `c`, one per change, or
/// why it cannot be written. A one-byte change is exactly what it always
/// was. A 16- or 32-bit change is placed by the gate's own run logic
/// ([`core_ram::RamMap::write_bytes`] over the binding's measured rows): one
/// aligned run of RetroArch offsets, in the value's order or exactly
/// reversed, so RetroArch writes the same bytes the finder verified (on the
/// N64, a big-endian 16-bit value becomes a little-endian entry at the
/// swapped offset). A run that is not one plain run is refused, never split.
pub fn cht_writes(rule: &ExportRule, c: &SavedCheat) -> Result<Vec<ChtWrite>, String> {
    cht_writes_in(rule, c, Use::Folder)
}

/// Where a `.cht` is used: RetroArch's own cheat folder (normal play without
/// EmuWiz), or EmuWiz's Play with cheats launch, which checks the memory map
/// itself before a Game Boy work RAM bank 1 cheat is turned on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Folder,
    Play,
}

/// [`cht_writes`] for one [`Use`].
pub fn cht_writes_in(rule: &ExportRule, c: &SavedCheat, to: Use) -> Result<Vec<ChtWrite>, String> {
    place(rule, c, WIDE_MEASURED.contains(&rule.profile), to)
}

/// Play only: the handler-1 addresses among `writes` that are an original
/// Game Boy game's work RAM bank 1, which the launch turns on only after
/// its memory-map check.
pub fn gb_bank1_wires(rule: &ExportRule, writes: &[ChtWrite]) -> Vec<u32> {
    if rule.profile != "game-boy-gambatte" {
        return Vec::new();
    }
    writes
        .iter()
        .map(|w| w.address)
        .filter(|&a| {
            a.checked_add(GAME_BOY_CHEAT_BASE).is_some_and(|real| {
                super::write::GAME_BOY_WRAM1.contains(&super::write::Span::of(real, 1))
            })
        })
        .collect()
}

/// Machines where RetroArch's own 16- and 32-bit handler-1 entries were
/// measured to write the bytes the finder verified (RetroArch 1.21.0). A
/// wider value is offered for no other machine.
pub const WIDE_MEASURED: &[&str] = &["nintendo-64-parallel-n64", "nintendo-ds-melonds"];

fn place(
    rule: &ExportRule,
    c: &SavedCheat,
    wide_ok: bool,
    to: Use,
) -> Result<Vec<ChtWrite>, String> {
    let max = super::write::profile_max_width(rule.profile);
    let map = core_ram::binding(rule.profile)
        .map(|b| core_ram::RamMap::verify(b, b.rows, b.rows.len() as u64));
    let mut out = Vec::new();
    for o in c.ops() {
        let value = super::workshop::stored_value(&o.ty, o.value)
            .ok_or_else(|| format!("its type {} is not known", o.ty))?;
        let width = value.width();
        if width > max {
            return Err("a value in it is wider than this machine changes".into());
        }
        if width == 1 {
            let address = rule
                .cht_address_in(o.address, to)
                .ok_or("its place is outside the work RAM that can be changed")?;
            out.push(ChtWrite {
                address,
                size: 3,
                big_endian: false,
                value: o.value,
            });
            continue;
        }
        if !wide_ok {
            return Err(
                "RetroArch's cheat file is not measured yet for values wider than a byte on \
                 this machine"
                    .into(),
            );
        }
        // Every byte must be writable, as for a one-byte change.
        if (0..width).any(|i| rule.cht_address_in(o.address + i, to).is_none()) {
            return Err("its place is outside the work RAM that can be changed".into());
        }
        let map = match &map {
            Some(Ok(m)) => m,
            _ => return Err("a value wider than a byte is not offered for this machine".into()),
        };
        let run = map
            .write_bytes(o.address, &value.bytes())
            .map_err(|r| r.0)?;
        let n = width as usize;
        let wire = run.wire_bytes();
        let little = &o.value.to_le_bytes()[..n];
        let big = &o.value.to_be_bytes()[4 - n..];
        let big_endian = if wire == little {
            false
        } else if wire == big {
            true
        } else {
            return Err("its bytes are not one plain run in RetroArch's memory".into());
        };
        out.push(ChtWrite {
            address: run.offset(),
            size: if n == 2 { 4 } else { 5 },
            big_endian,
            value: o.value,
        });
    }
    Ok(out)
}

/// Picks the cheats a RetroArch file may hold: this machine's, verified
/// freeze, every change in writable work RAM ([`cht_writes`]), verified for
/// RetroArch's own core (`target_core`, its SHA-256). Order is kept.
pub fn choose(rule: &ExportRule, cheats: &[SavedCheat], target_core: Option<&str>) -> Chosen {
    choose_in(rule, cheats, target_core, Use::Folder)
}

/// [`choose`] for one [`Use`].
pub fn choose_in(
    rule: &ExportRule,
    cheats: &[SavedCheat],
    target_core: Option<&str>,
    to: Use,
) -> Chosen {
    let mut chosen = Chosen::default();
    for c in cheats {
        let why = if c.profile != rule.profile {
            Some("it was made with another machine or core".to_string())
        } else if c.kind == KIND_SET_ONCE {
            Some(SET_ONCE_REASON.to_string())
        } else if c.kind != KIND_FREEZE {
            Some("its kind is not known".to_string())
        } else if c.stage != Stage::BehaviourVerified {
            Some("it is not verified here yet (try it, then answer)".to_string())
        } else if let Err(why) = cht_writes_in(rule, c, to) {
            Some(why)
        } else if !c.verified_for(target_core) {
            Some(
                "it was verified on a different emulator version than RetroArch's own core"
                    .to_string(),
            )
        } else {
            None
        };
        match why {
            None => chosen.included.push(c.clone()),
            Some(w) => chosen.left_out.push((c.clone(), w)),
        }
    }
    chosen
}

/// The `.cht` text: handler 1, set to value, every entry turned off. A
/// cheat of several changes is one entry per change, named `name (1/2)`,
/// ...; they are meant to be turned on and off together. Only chosen
/// cheats are rendered ([`choose`]), so every one has its entries.
pub fn render_cht(rule: &ExportRule, cheats: &[SavedCheat]) -> String {
    render_cht_in(rule, cheats, Use::Folder)
}

/// [`render_cht`] for one [`Use`].
pub fn render_cht_in(rule: &ExportRule, cheats: &[SavedCheat], to: Use) -> String {
    let entries: Vec<(String, ChtWrite)> = cheats
        .iter()
        .flat_map(|c| {
            let writes = cht_writes_in(rule, c, to).unwrap_or_default();
            let n = writes.len();
            writes.into_iter().enumerate().map(move |(i, w)| {
                let name = if n == 1 {
                    description(c)
                } else {
                    format!("{} ({}/{n})", description(c), i + 1)
                };
                (name, w)
            })
        })
        .collect();
    let mut out = format!("cheats = {}\n\n", entries.len());
    for (i, (name, w)) in entries.iter().enumerate() {
        out.push_str(&entry_text(i, name, w));
        out.push('\n');
    }
    out
}

/// A cheat's name as its description in the file (a `"` becomes `'`).
fn description(c: &SavedCheat) -> String {
    c.name
        .chars()
        .map(|ch| if ch == '"' { '\'' } else { ch })
        .collect()
}

/// One single-byte cheat's lines at index `i`, turned off (the update path
/// adds only these).
fn render_entry(rule: &ExportRule, i: usize, c: &SavedCheat) -> String {
    let w = ChtWrite {
        // Chosen cheats have one; a cheat without is off and out of reach.
        address: rule.cht_address(c.address).unwrap_or(u32::MAX),
        size: 3,
        big_endian: false,
        value: c.value,
    };
    entry_text(i, &description(c), &w)
}

/// One entry's lines at index `i`, turned off.
fn entry_text(i: usize, name: &str, w: &ChtWrite) -> String {
    entry_text_in(i, name, w, false)
}

/// [`entry_text`] switched on or off (Explore's disposable session turns its
/// entries on; the exports above are always off).
pub(crate) fn entry_text_in(i: usize, name: &str, w: &ChtWrite, enabled: bool) -> String {
    let rows: [(&str, String); 20] = [
        ("desc", name.to_string()),
        ("code", String::new()),
        ("enable", enabled.to_string()),
        ("handler", "1".into()),
        ("memory_search_size", w.size.to_string()),
        ("cheat_type", "1".into()),
        ("value", w.value.to_string()),
        ("address", w.address.to_string()),
        ("address_bit_position", "0".into()),
        ("big_endian", w.big_endian.to_string()),
        ("repeat_count", "1".into()),
        ("repeat_add_to_value", "0".into()),
        ("repeat_add_to_address", "1".into()),
        ("rumble_type", "0".into()),
        ("rumble_value", "0".into()),
        ("rumble_port", "0".into()),
        ("rumble_primary_strength", "0".into()),
        ("rumble_primary_duration", "0".into()),
        ("rumble_secondary_strength", "0".into()),
        ("rumble_secondary_duration", "0".into()),
    ];
    rows.iter()
        .map(|(k, v)| format!("cheat{i}_{k} = \"{v}\"\n"))
        .collect()
}

/// RetroArch's file name for this game: the content file's name without
/// its extension, plus `.cht`. Refused when that name is not plain.
pub fn cht_file_name(content: &Path) -> Result<String, String> {
    // The name RetroArch itself looks for, or the file is never loaded.
    let stem = crate::patch_manager::retroarch_cheat_basename(content)
        .ok_or("the game file's name cannot be used for a RetroArch cheat file")?;
    if stem.is_empty()
        || stem.trim() != stem
        || stem.contains(['/', '\\'])
        || stem.chars().any(char::is_control)
    {
        return Err("the game file's name cannot be used for a RetroArch cheat file".into());
    }
    Ok(format!("{stem}.cht"))
}

/// What is at the destination now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Existing {
    Absent,
    /// A cheat file EmuWiz can read with certainty, and what would be added.
    Present(Merge),
    /// A file that cannot be read with certainty: never changed. The reason.
    Unreadable(String),
}

/// One cheat that stays out of an update, and why.
pub type Skipped = (SavedCheat, String);

/// An existing file and what an update would do to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merge {
    /// SHA-256 of the existing file as previewed.
    pub previous_sha256: String,
    /// The cheats already there: name and whether on. All kept as they are.
    pub kept: Vec<(String, bool)>,
    /// New cheats, appended turned off.
    pub additions: Vec<SavedCheat>,
    /// Already there (same place, same value).
    pub duplicates: Vec<Skipped>,
    /// Would fight with a cheat already there, or share its name.
    pub conflicts: Vec<Skipped>,
    /// Kept cheats whose effect cannot be compared (codes and the like).
    pub not_compared: usize,
}

/// One planned export, worked out fresh each time (preview and write).
#[derive(Debug, Clone)]
pub struct Plan {
    pub rule: &'static ExportRule,
    pub cheat_root: PathBuf,
    pub file_name: String,
    pub destination: PathBuf,
    pub chosen: Chosen,
    /// What the file would hold.
    pub text: String,
    pub existing: Existing,
}

pub fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// Works out the export: which cheats, the text and what is there now
/// (through the installer's own destination safety check).
pub fn plan(
    cheats: &[SavedCheat],
    content: &Path,
    target: &RetroArchTarget,
    target_core: Option<&str>,
) -> Result<Plan, String> {
    let file_name = cht_file_name(content)?;
    let rule = target.rule;
    let chosen = choose(rule, cheats, target_core);
    let mut text = render_cht(rule, &chosen.included);
    let assessment = assess_destination(
        &target.cheat_root,
        OsStr::new(rule.folder),
        OsStr::new(&file_name),
    )
    .map_err(|e| format!("RetroArch's cheat folder is not safe to write: {e}"))?;
    let destination = assessment.proposed_destination.path().to_path_buf();
    let existing = match assessment.destination_state {
        DestinationState::Absent => Existing::Absent,
        DestinationState::RegularFile => {
            let bytes = read_cht(&destination)
                .map_err(|e| format!("{} could not be read: {e}", destination.display()))?;
            match merge(rule, &bytes, &chosen.included) {
                Ok((m, merged)) => {
                    text = merged;
                    Existing::Present(m)
                }
                Err(why) => Existing::Unreadable(why),
            }
        }
        other => {
            return Err(format!(
                "{} is not a plain file ({other:?})",
                destination.display()
            ));
        }
    };
    Ok(Plan {
        rule,
        cheat_root: target.cheat_root.clone(),
        file_name,
        destination,
        chosen,
        text,
        existing,
    })
}

/// At most the parser's own bound is ever read.
pub(crate) fn read_cht(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| {
            f.take(MAX_CHT_FILE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_CHT_FILE_BYTES {
        return Err("it is too large for a cheat file".into());
    }
    Ok(bytes)
}

/// Reads a cheat file only when nothing in it is uncertain. A cheat without
/// a code is normal (memory cheats have none).
pub(crate) fn read_certain(bytes: &[u8]) -> Result<ChtDocument, String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err("it starts with a byte-order mark".into());
    }
    let doc = parse_cht_bytes(bytes).map_err(|e| e.detail)?;
    if let Some(w) = doc.warnings.first() {
        return Err(w.detail.clone());
    }
    if doc.declared_count.is_none() {
        return Err("it does not say how many cheats it holds".into());
    }
    // `#include` and `#reference` pull in other files in RetroArch.
    if let Some(line) = std::str::from_utf8(bytes)
        .unwrap_or_default()
        .lines()
        .map(str::trim_start)
        .find(|l| l.starts_with("#include") || l.starts_with("#reference"))
    {
        return Err(format!("it pulls in another file ({line})"));
    }
    for e in &doc.entries {
        if let Some(w) = e.blocking_warnings().find(|w| {
            !matches!(
                w.kind,
                ChtEntryWarningKind::MissingCode | ChtEntryWarningKind::EmptyCode
            )
        }) {
            return Err(format!("cheat {}: {}", e.index, w.detail));
        }
    }
    Ok(doc)
}

pub(super) fn number(v: &str) -> Option<u32> {
    match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => v.parse().ok(),
    }
}

pub(super) fn field(e: &ChtEntry, name: &str) -> Option<u32> {
    number(&e.extra_fields.iter().find(|(k, _)| k == name)?.1)
}

/// How an existing cheat relates to one of ours.
enum Relation {
    Apart,
    Duplicate,
    Conflict,
    NotComparable,
}

fn relation(rule: &ExportRule, e: &ChtEntry, c: &SavedCheat) -> Relation {
    let Some(ours) = rule.cht_address(c.address).map(u64::from) else {
        return Relation::Conflict;
    };
    let (Some(1), Some(size), Some(kind), Some(value), Some(address), Some(count), Some(step)) = (
        field(e, "handler"),
        field(e, "memory_search_size"),
        field(e, "cheat_type"),
        field(e, "value"),
        field(e, "address"),
        field(e, "repeat_count"),
        field(e, "repeat_add_to_address"),
    ) else {
        return Relation::NotComparable;
    };
    let address = u64::from(address);
    if address == ours && size == 3 && kind == 1 && value == c.value && count <= 1 {
        return Relation::Duplicate;
    }
    // Every byte it may touch, counted generously.
    let width = match size {
        0..=3 => 1u64,
        4 => 2,
        _ => 4,
    };
    let repeats = u64::from(count.max(1)) - 1;
    let end = repeats
        .saturating_mul(u64::from(step.max(1)))
        .saturating_mul(width)
        .saturating_add(address + width);
    if (address..end).contains(&ours) {
        Relation::Conflict
    } else {
        Relation::Apart
    }
}

pub(super) fn fold(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Adds `wanted` (turned off) to an existing file. Returns what happens to
/// each and the new text: the existing bytes with only the `cheats` count
/// changed, and the additions after them. Refused when the file cannot be
/// read with certainty.
pub fn merge(
    rule: &ExportRule,
    existing: &[u8],
    wanted: &[SavedCheat],
) -> Result<(Merge, String), String> {
    let doc = read_certain(existing)?;
    let old = std::str::from_utf8(existing).map_err(|e| e.to_string())?;
    let mut m = Merge {
        previous_sha256: sha_hex(existing),
        kept: doc
            .entries
            .iter()
            .map(|e| (e.effective_description(), e.enabled_by_default))
            .collect(),
        additions: Vec::new(),
        duplicates: Vec::new(),
        conflicts: Vec::new(),
        not_compared: doc
            .entries
            .iter()
            .filter(|e| {
                wanted
                    .first()
                    .is_some_and(|c| matches!(relation(rule, e, c), Relation::NotComparable))
            })
            .count(),
    };
    'wanted: for c in wanted {
        // Adding to a file the person already has is for one-byte cheats
        // (one entry each, compared one to one); others go into a new file.
        if !matches!(cht_writes(rule, c).as_deref(), Ok([w]) if w.size == 3) {
            m.conflicts.push((
                c.clone(),
                "it makes several changes or a wider change; it can go into a new cheat file, \
                 not added to one already there"
                    .to_string(),
            ));
            continue 'wanted;
        }
        let name = fold(&description(c));
        let mut clash = None;
        for e in &doc.entries {
            match relation(rule, e, c) {
                Relation::Duplicate => {
                    m.duplicates.push((
                        c.clone(),
                        format!(
                            "already there as \"{}\" ({})",
                            e.effective_description(),
                            if e.enabled_by_default { "on" } else { "off" }
                        ),
                    ));
                    continue 'wanted;
                }
                Relation::Conflict => {
                    clash.get_or_insert(format!(
                        "\"{}\" in the file already changes the same place",
                        e.effective_description()
                    ));
                }
                _ if e.description.as_deref().map(fold).as_deref() == Some(name.as_str()) => {
                    clash.get_or_insert(
                        "the file already has a different cheat with this name".to_string(),
                    );
                }
                _ => {}
            }
        }
        for a in &m.additions {
            if a.address == c.address && a.value == c.value {
                m.duplicates.push((
                    c.clone(),
                    format!("the same as \"{}\", which is being added", a.name),
                ));
                continue 'wanted;
            }
            if a.address == c.address || fold(&description(a)) == name {
                clash.get_or_insert(format!(
                    "\"{}\", which is being added, has the same place or name",
                    a.name
                ));
            }
        }
        match clash {
            Some(why) => m.conflicts.push((c.clone(), why)),
            None => m.additions.push(c.clone()),
        }
    }
    if m.additions.is_empty() {
        return Ok((m, old.to_string()));
    }
    let text = append(old, doc.entries.len(), m.additions.len(), |i, n| {
        render_entry(rule, i, &m.additions[n])
    })?;
    check_merged(rule, &doc, &m, &text)?;
    Ok((m, text))
}

/// The line that says how many cheats there are, saying `count` instead.
pub(super) fn recounted(line: &str, count: usize) -> Option<String> {
    let (key, value) = line.split_once('=').filter(|(k, _)| k.trim() == "cheats")?;
    let start = value.find(|ch: char| ch.is_ascii_digit())?;
    let end = start
        + value[start..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
    Some(format!("{key}={}{count}{}", &value[..start], &value[end..]))
}

/// `old` with its `cheats` count raised and `add` new entries after it, in its
/// own line endings. Nothing else changes. `render` gives the text of new entry
/// `n` at file index `i`.
pub(super) fn append(
    old: &str,
    count: usize,
    add: usize,
    render: impl Fn(usize, usize) -> String,
) -> Result<String, String> {
    let eol = if old.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(old.len() + add * 700);
    let mut counted = false;
    for line in old.split_inclusive('\n') {
        match recounted(line, count + add).filter(|_| !counted) {
            Some(new) => {
                out.push_str(&new);
                counted = true;
            }
            None => out.push_str(line),
        }
    }
    if !counted {
        return Err("its cheat count could not be found".into());
    }
    if !out.ends_with('\n') {
        out.push_str(eol);
    }
    for n in 0..add {
        out.push_str(eol);
        out.push_str(&render(count + n, n).replace('\n', eol));
    }
    Ok(out)
}

/// Every entry of `old` is in `new`, at the same index and unchanged.
pub(super) fn same_entries(old: &[ChtEntry], new: &[ChtEntry]) -> bool {
    let values = |e: &ChtEntry| {
        e.source_fields
            .iter()
            .map(|f| (f.field.clone(), f.raw_source.clone(), f.full_value_sha256))
            .collect::<Vec<_>>()
    };
    old.len() <= new.len()
        && old
            .iter()
            .zip(new)
            .all(|(a, b)| a.index == b.index && values(a) == values(b))
}

/// The merged text must read back as every old cheat unchanged, then the
/// additions, each turned off.
fn check_merged(rule: &ExportRule, old: &ChtDocument, m: &Merge, text: &str) -> Result<(), String> {
    let bad = || "the updated file could not be checked, so it is not offered".to_string();
    let new = read_certain(text.as_bytes()).map_err(|_| bad())?;
    let n = old.entries.len();
    if new.entries.len() != n + m.additions.len()
        || new.global_fields != old.global_fields
        || new.preserved_comments != old.preserved_comments
    {
        return Err(bad());
    }
    let same = same_entries(&old.entries, &new.entries);
    let added = m.additions.iter().zip(&new.entries[n..]).all(|(c, e)| {
        !e.enabled_by_default
            && e.description.as_deref() == Some(description(c).as_str())
            && matches!(relation(rule, e, c), Relation::Duplicate)
    });
    if same && added { Ok(()) } else { Err(bad()) }
}

/// What differs between the file EmuWiz wrote (`recorded`) and the file now
/// (`current`), in words. Comparing cheats, not bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Only what RetroArch itself does when it closes: layout, and on/off.
    pub retroarch_like: bool,
    pub lines: Vec<String>,
}

pub fn describe_change(recorded: &[u8], current: &[u8]) -> Change {
    let unreadable = |what: &str, why: String| Change {
        retroarch_like: false,
        lines: vec![format!("{what} cannot be read with certainty ({why}).")],
    };
    let a = match read_certain(recorded) {
        Ok(d) => d,
        Err(why) => return unreadable("The file EmuWiz wrote", why),
    };
    let b = match read_certain(current) {
        Ok(d) => d,
        Err(why) => return unreadable("The file there now", why),
    };
    // Everything but on/off and order.
    let body = |e: &ChtEntry| {
        let mut f = e.extra_fields.clone();
        f.sort();
        (e.description.clone(), e.code.clone().unwrap_or_default(), f)
    };
    let name = ChtEntry::effective_description;
    let mut rest: Vec<&ChtEntry> = b.entries.iter().collect();
    let mut lines = Vec::new();
    let mut gone: Vec<&ChtEntry> = Vec::new();
    let mut retroarch_like = true;
    for e in &a.entries {
        // Prefer the same on/off state when a cheat is there twice.
        let found = rest
            .iter()
            .position(|o| body(o) == body(e) && o.enabled_by_default == e.enabled_by_default)
            .or_else(|| rest.iter().position(|o| body(o) == body(e)));
        match found {
            Some(i) => {
                let o = rest.remove(i);
                if o.enabled_by_default != e.enabled_by_default {
                    lines.push(format!(
                        "\"{}\" was turned {}.",
                        name(e),
                        if o.enabled_by_default { "on" } else { "off" }
                    ));
                }
            }
            None => gone.push(e),
        }
    }
    for e in gone {
        retroarch_like = false;
        match rest.iter().position(|o| name(o) == name(e)) {
            Some(i) => {
                rest.remove(i);
                lines.push(format!("\"{}\" was changed.", name(e)));
            }
            None => lines.push(format!("\"{}\" was removed.", name(e))),
        }
    }
    for e in rest {
        retroarch_like = false;
        lines.push(format!("\"{}\" was added.", name(e)));
    }
    if a.global_fields != b.global_fields || a.preserved_comments != b.preserved_comments {
        retroarch_like = false;
        lines.push("Other lines in the file were changed.".into());
    }
    if lines.is_empty() {
        lines.push(
            "The cheats and their on/off states are the same; only the layout differs.".into(),
        );
    }
    Change {
        retroarch_like,
        lines,
    }
}

/// The installer entry for one staged `.cht` (`source`, holding exactly
/// `plan.text`). The match is this game's own file identity: the cheats
/// were saved for it, never matched by name.
pub fn installer_entry(plan: &Plan, source: &Path, game_sha256: &str) -> CheatAvailabilityEntry {
    let change = match &plan.existing {
        Existing::Absent => FileChange::New,
        Existing::Present(m) if m.additions.is_empty() => {
            FileChange::Same(m.previous_sha256.clone())
        }
        Existing::Present(m) => FileChange::Update(m.previous_sha256.clone()),
        Existing::Unreadable(_) => FileChange::Refused,
    };
    StagedCht {
        file_name: &plan.file_name,
        destination: &plan.destination,
        text: &plan.text,
        platform: Some(plan.rule.platform),
        emulator: plan.rule.emulator,
        cheats: plan.chosen.included.len(),
        change,
        game_sha256: Some(game_sha256),
        evidence: format!("EmuWiz Cheat Finder cheats saved for game file sha256 {game_sha256}"),
    }
    .installer_entry(source)
}

/// What writing a staged file does to the one there now (its SHA-256).
pub(super) enum FileChange {
    New,
    Same(String),
    Update(String),
    /// It cannot be read with certainty, so it is never changed.
    Refused,
}

/// One cheat file ready for the installer, whoever planned it.
pub(super) struct StagedCht<'a> {
    pub file_name: &'a str,
    pub destination: &'a Path,
    pub text: &'a str,
    pub platform: Option<&'a str>,
    pub emulator: &'a str,
    pub cheats: usize,
    pub change: FileChange,
    pub game_sha256: Option<&'a str>,
    /// How the exact game was recognised.
    pub evidence: String,
}

impl StagedCht<'_> {
    pub(super) fn installer_entry(self, source: &Path) -> CheatAvailabilityEntry {
        let stem = self.file_name.trim_end_matches(".cht").to_string();
        let hash = sha_hex(self.text.as_bytes());
        let (action, state, reason, previous) = match self.change {
            FileChange::New => (
                CheatStagingAction::InstallNew,
                CheatInstalledState::NotInstalled,
                "emuwiz_cheat_finder_export",
                None,
            ),
            FileChange::Same(previous) => (
                CheatStagingAction::AlreadyInstalled,
                CheatInstalledState::ExactFilePresent,
                "emuwiz_cheat_finder_nothing_to_add",
                Some(previous),
            ),
            FileChange::Update(previous) => (
                CheatStagingAction::ReplaceDifferent,
                CheatInstalledState::DestinationOccupiedDifferentContent,
                "emuwiz_cheat_finder_update",
                Some(previous),
            ),
            FileChange::Refused => (
                CheatStagingAction::Conflict,
                CheatInstalledState::DestinationOccupiedDifferentContent,
                "existing_cheat_file_not_readable",
                None,
            ),
        };
        let record = CheatGameRecord {
            source_game_name: stem,
            source_platform: self.platform.map(Into::into),
            source_region: None,
            source_revision: None,
            source_identifier: None,
            source_content_hash: self.game_sha256.map(Into::into),
            target_emulator: Some(self.emulator.into()),
            cheat_count: self.cheats,
            cheats: Vec::new(),
            enabled_by_default_count: 0,
            source_file_path: EncodedPath::from_path(source),
            source_file_hash: Some(hash.clone()),
            format: CheatCatalogueFormat::RetroarchChtDirectory,
            parsing_complete: true,
            parsing_diagnostics: Vec::new(),
        };
        CheatAvailabilityEntry {
            game: record,
            game_match: CheatGameMatch {
                confidence: CheatMatchConfidence::Exact,
                evidence: vec![CheatMatchEvidence {
                    tier: "exact_content_hash",
                    detail: self.evidence,
                }],
                candidates: Vec::new(),
            },
            installed_state: state,
            installed_state_detail: Vec::new(),
            staging_candidate: matches!(
                action,
                CheatStagingAction::InstallNew
                    | CheatStagingAction::AlreadyInstalled
                    | CheatStagingAction::ReplaceDifferent
            ),
            destructive_if_applied: matches!(action, CheatStagingAction::ReplaceDifferent),
            staging_plan: CheatStagingPlan {
                source_cheat_path: EncodedPath::from_path(source),
                proposed_destination_path: Some(EncodedPath::from_path(self.destination)),
                source_file_hash: Some(hash),
                existing_destination_hash: previous,
                planned_action: action,
                reason,
            },
        }
    }
}

/// Writes the staged file through the installer: confirmed, into
/// RetroArch's folder for the core, with a journal. A new file never replaces
/// anything; an update (only with `update`) goes through the installer's
/// replace path: exact backup, atomic exchange, refused when the file is no
/// longer the previewed one. `Err`: RetroArch is running (`idle`, asked right
/// before the installer), nothing was touched.
#[allow(clippy::too_many_arguments)]
pub fn install(
    plan: &Plan,
    source: &Path,
    game_sha256: &str,
    data_dir: &Path,
    run_id: &str,
    now: u64,
    update: bool,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<CheatInstallRunOutcome, String> {
    let entry = installer_entry(plan, source, game_sha256);
    let into = (plan.cheat_root.as_path(), plan.rule.folder);
    install_entry(&entry, into, data_dir, (run_id, now), update, idle)
}

/// [`install`] for a ready entry: `into` is RetroArch's cheat folder and the
/// core's own folder in it, `run` the run's id and time.
fn install_entry(
    entry: &CheatAvailabilityEntry,
    into: (&Path, &str),
    data_dir: &Path,
    run: (&str, u64),
    update: bool,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<CheatInstallRunOutcome, String> {
    use crate::patch_manager::{
        CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME, CHEAT_INSTALL_RUNS_DIRECTORY_NAME,
    };
    let options = CheatInstallOptions {
        destination_root: into.0.to_path_buf(),
        allow_replace_different: update,
        dry_run: false,
        confirmed: true,
        journal_directory: data_dir.join(CHEAT_INSTALL_RUNS_DIRECTORY_NAME),
        backup_directory: data_dir.join(CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME),
        run_id: run.0.to_string(),
        started_at_unix_seconds: run.1,
        catalogue_source: CATALOGUE_SOURCE.into(),
        destination_folder: Some(into.1.into()),
    };
    idle(into.0)?;
    Ok(execute_cheat_install_run(
        std::slice::from_ref(entry),
        &options,
    ))
}

/// Writes one staged file into `into` (RetroArch's cheat folder and the core's
/// folder in it) and keeps the copy History compares with where it looks for it.
pub(super) fn write_staged(
    staged: StagedCht<'_>,
    into: (&Path, &str),
    data_dir: &Path,
    run: (&str, u64),
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    use super::cheat_store;
    let update = matches!(staged.change, FileChange::Update(_));
    cheat_store::data_folder(data_dir)?;
    let kept = cheat_store::default_export_dir(&data_dir.join("cheat-workshop"))?.join("retroarch");
    cheat_store::real_dir(&kept)?;
    let stem = staged.file_name.trim_end_matches(".cht");
    let source = kept.join(format!("{stem}-{}.cht", run.0));
    cheat_store::write_export_file(&source, staged.text.as_bytes())?;
    let entry = staged.installer_entry(&source);
    let outcome = install_entry(&entry, into, data_dir, run, update, idle)?;
    let written = outcome
        .run
        .entries
        .first()
        .ok_or("the installer reported nothing")?;
    // The installer's one failure that leaves the new file in place: the old
    // one changed in the very moment of the exchange and is kept beside it.
    if written.reason_code == "displaced_file_kept" {
        return Err(format!(
            "The cheat file changed while it was being written, so please check it: {}.",
            written.detail.join("; ")
        ));
    }
    if !written.applied {
        return Err(format!(
            "Nothing was changed: {} ({}).",
            written.detail.join("; "),
            written.reason_code
        ));
    }
    match &outcome.journal_error {
        Some(why) => Err(format!(
            "The file was changed, but its record could not be completed: {why}. Check History."
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests;
