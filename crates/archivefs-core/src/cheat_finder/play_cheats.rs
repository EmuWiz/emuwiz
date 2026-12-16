//! Stage B: Play with the cheats a person turned on for a game, from EmuWiz's
//! own cheat library, through the existing RetroArch cheat launch
//! (`launch::cheat_runtime_retroarch`: a disposable profile seeded from the
//! person's settings, real saves, a launch-owned cheat file that RetroArch
//! applies on load). Nothing here launches anything or touches RetroArch's
//! own cheat folders, saves or settings.
//!
//! What goes in, checked again at every Play (never trusted from the page):
//! - the game file is the one the cheats were saved for (its SHA-256, read
//!   now, names the store file);
//! - at least one cheat is on, and each was seen working. A freeze that is on
//!   is held from the start. The game's other freezes go in turned off, and a
//!   set-once cheat is never held: both can be switched or used once while the
//!   game runs (`launch::cheat_runtime_retroarch::live`);
//! - its machine's rule is for the core being launched, the game passes that
//!   machine's content rule (a game with a save chip is never changed), the
//!   place is in writable work RAM, and the cheat was verified on this exact
//!   core file (or re-verified on it).
//!
//! The cheats that pass are written to one private source file in the store
//! (`play/<game sha256>.cht`, 0600, replaced whole). The launch fingerprints
//! that file, copies only the chosen cheats into its own profile, and removes
//! that profile afterwards; the source stays as a record of what was played.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::cheat_store::{CheatStore, GameKey, KIND_FREEZE, KIND_SET_ONCE, SavedCheat, real_dir};
use super::native_export::{self, ExportRule};
use super::retroarch_stdin::build_check;
use super::verified_builds::VerifiedBuilds;
use super::{disc_key, pine, profiles, workshop};
use crate::launch::cheat_runtime_retroarch::live::LiveCheat;

/// What Play will do with this game's cheats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayCheats {
    /// The game file's SHA-256, hex: the identity the cheats belong to.
    pub game_sha256: String,
    /// The private source file holding exactly `included`.
    pub source: Option<PathBuf>,
    /// Turned on and usable with this core: RetroArch applies them on load.
    pub included: Vec<SavedCheat>,
    /// In the cheat file but not held at the start: set-once cheats, and
    /// this game's other freezes. Switched or used while the game runs.
    pub ready: Vec<SavedCheat>,
    /// Turned on but not used in this launch, with the reason in words.
    pub left_out: Vec<(SavedCheat, String)>,
    /// The `.cht` (handler-1) addresses of `included` cheats in an original
    /// Game Boy game's work RAM bank 1: the launch writes them turned off and
    /// turns them on only after its own memory-map check (owner 2026-12-03).
    /// Those of `ready` cheats are in it too.
    pub gb_bank1_wires: Vec<u32>,
    /// `included`, then `ready`, as the launch switches them.
    pub live: Vec<LiveCheat>,
}

impl PlayCheats {
    /// One line for the Play button's caption.
    pub fn summary(&self) -> String {
        match (self.included.len(), self.left_out.len()) {
            (0, 0) if !self.ready.is_empty() => {
                "Plays with your cheats ready to use in the game.".into()
            }
            (0, n) if !self.ready.is_empty() => format!(
                "Plays with your cheats ready to use in the game; {n} cannot be used with this emulator."
            ),
            (0, 0) => "No cheats are on for this game.".into(),
            (0, n) => format!(
                "{n} cheat{} on, but none can be used with this emulator.",
                s(n)
            ),
            (n, 0) => format!("Plays with {n} cheat{} on.", s(n)),
            (n, m) => format!(
                "Plays with {n} cheat{} on; {m} cannot be used with this emulator.",
                s(n)
            ),
        }
    }
}

fn s(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// What a page says about a set-once cheat.
pub const SET_ONCE_IN_PLAY: &str = "it changes the value once, so it is never held; \
     use it once while the game runs";

/// A file's SHA-256, hex (read only).
pub fn file_sha256(path: &Path) -> Result<String, String> {
    let mut f =
        fs::File::open(path).map_err(|e| format!("{} could not be read: {e}", path.display()))?;
    let mut sha = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("{} could not be read: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
    }
    Ok(sha.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Decides one turned-on cheat for this launch: `None` uses it.
fn reason_left_out(
    c: &SavedCheat,
    core_stem: &str,
    core_sha256: &str,
    content: &Path,
    rule: Option<&ExportRule>,
) -> Option<String> {
    let Some(rule) = rule else {
        return Some("cheats for this machine cannot be used during Play yet".into());
    };
    if rule.core_stem != core_stem {
        return Some(format!(
            "it was made with the {} core, and this game starts with {core_stem}",
            rule.folder
        ));
    }
    if !rule.allows(content) {
        return Some(
            "this game file is one EmuWiz may only search (for example, it has a save chip)".into(),
        );
    }
    // A set-once cheat is held by RetroArch for a few frames only, when the
    // person asks for it; every other rule is the same.
    let mut as_entry = c.clone();
    if c.kind == KIND_SET_ONCE {
        as_entry.kind = KIND_FREEZE.into();
    }
    let chosen = native_export::choose_in(
        rule,
        std::slice::from_ref(&as_entry),
        Some(core_sha256),
        native_export::Use::Play,
    );
    chosen.left_out.into_iter().next().map(|(_, why)| why)
}

/// Reads this game's turned-on cheats and decides which RetroArch applies
/// when `content` is started with `core_file` (stem `core_stem`). Writes the
/// private source file only when at least one cheat is used. `Ok(None)`: no
/// cheat is on (plain Play).
pub fn prepare(
    store: &CheatStore,
    store_root: &Path,
    content: &Path,
    core_stem: &str,
    core_file: &Path,
) -> Result<Option<PlayCheats>, String> {
    prepare_with(
        store,
        store_root,
        content,
        core_stem,
        core_file,
        None,
        WhenNoneOn::Nothing,
    )
}

/// What to do for a game with saved cheats of which none is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenNoneOn {
    /// There is nothing to prepare.
    Nothing,
    /// Prepare the ones that fit, all off, so they can be switched on while
    /// the game runs (owner 2026-12-13).
    Ready,
}

/// [`prepare`] with exactly the cheats `on` (library ids) turned on, for a
/// restart that keeps what the person had switched on in the game. The
/// library is not changed.
pub fn prepare_with(
    store: &CheatStore,
    store_root: &Path,
    content: &Path,
    core_stem: &str,
    core_file: &Path,
    on: Option<&[String]>,
    none_on: WhenNoneOn,
) -> Result<Option<PlayCheats>, String> {
    let key = GameKey::of_file(content)?;
    let mut all = store.list(&key)?;
    if let Some(on) = on {
        for c in &mut all {
            c.enabled = on.contains(&c.id);
        }
    }
    let any_on = all.iter().any(|c| c.enabled);
    if !any_on && none_on == WhenNoneOn::Nothing {
        return Ok(None);
    }
    let core_sha256 = file_sha256(core_file)?;
    // Saved with another version of this core, whose addresses are known to
    // be the same: as good as saved with this one. The library is not changed.
    let builds = VerifiedBuilds::at(store_root);
    for c in &mut all {
        if !c.verified_for(Some(&core_sha256))
            && build_check::carries_over(&c.profile, &c.core_sha256, &core_sha256, &builds)
        {
            c.core_sha256.clone_from(&core_sha256);
        }
    }
    let (on, off): (Vec<SavedCheat>, Vec<SavedCheat>) = all.into_iter().partition(|c| c.enabled);
    let mut play = PlayCheats {
        game_sha256: key.sha_hex(),
        source: None,
        included: Vec::new(),
        ready: Vec::new(),
        left_out: Vec::new(),
        gb_bank1_wires: Vec::new(),
        live: Vec::new(),
    };
    let mut rule_used: Option<&'static ExportRule> = None;
    for c in on {
        let rule = native_export::rule_for(&c.profile);
        match reason_left_out(&c, core_stem, &core_sha256, content, rule) {
            None => {
                // One machine per launch: a Genesis Plus GX launch is one of
                // Mega Drive, Master System or Game Gear, never two.
                match rule_used {
                    Some(r) if Some(r) != rule => play
                        .left_out
                        .push((c, "it was made for another machine on the same core".into())),
                    _ => {
                        rule_used = rule;
                        if c.kind == KIND_SET_ONCE {
                            play.ready.push(c);
                        } else {
                            play.included.push(c);
                        }
                    }
                }
            }
            Some(why) => play.left_out.push((c, why)),
        }
    }
    if !any_on {
        rule_used = off.iter().find_map(|c| {
            let rule = native_export::rule_for(&c.profile)?;
            reason_left_out(c, core_stem, &core_sha256, content, Some(rule))
                .is_none()
                .then_some(rule)
        });
    }
    if let Some(rule) = rule_used {
        // The game's other cheats, off until asked for. One that cannot be
        // used needs no words: the person did not turn it on.
        play.ready.extend(off.into_iter().filter(|c| {
            native_export::rule_for(&c.profile) == Some(rule)
                && reason_left_out(c, core_stem, &core_sha256, content, Some(rule)).is_none()
        }));
        let all: Vec<SavedCheat> = play.included.iter().chain(&play.ready).cloned().collect();
        for c in &all {
            let writes = native_export::cht_writes_in(rule, c, native_export::Use::Play)?;
            // A cheat is turned on whole: all its writes wait for the check
            // when any of them is in bank 1.
            if !native_export::gb_bank1_wires(rule, &writes).is_empty() {
                play.gb_bank1_wires.extend(writes.iter().map(|w| w.address));
            }
            let mut bytes = Vec::new();
            for op in c.ops() {
                let value = workshop::stored_value(&op.ty, op.value)
                    .ok_or_else(|| format!("its type {} is not known", op.ty))?;
                bytes.extend((op.address..).zip(value.bytes()));
            }
            play.live.push(LiveCheat {
                id: c.id.clone(),
                name: c.name.clone(),
                once: c.kind == KIND_SET_ONCE,
                start_on: c.enabled && c.kind != KIND_SET_ONCE,
                profile: c.profile.clone(),
                writes,
                bytes,
            });
        }
        play.source = Some(write_source(store_root, &key, rule, &all)?);
    }
    Ok(Some(play))
}

/// What PCSX2's Play will do with a PlayStation 2 disc's turned-on cheats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ps2PlayCheats {
    /// `<store>/play/<SERIAL>_<CRC>.pnach`, holding exactly `included`: the
    /// file the existing PCSX2 cheat launch takes, named as PCSX2 names
    /// cheats for this disc, so the launch checks it against the game.
    pub source: Option<PathBuf>,
    pub included: Vec<SavedCheat>,
    pub left_out: Vec<(SavedCheat, String)>,
}

impl Ps2PlayCheats {
    pub fn summary(&self) -> String {
        match (self.included.len(), self.left_out.len()) {
            (0, 0) => "No cheats are on for this game.".into(),
            (0, n) => format!("{n} cheat{} on, but none can be used in PCSX2.", s(n)),
            (n, 0) => format!("Plays in PCSX2 with {n} cheat{} on.", s(n)),
            (n, m) => format!(
                "Plays in PCSX2 with {n} cheat{} on; {m} cannot be used.",
                s(n)
            ),
        }
    }
}

/// The cheat-store key of the PlayStation 2 disc `content`, only when some
/// game with saved cheats has exactly its size: then the disc's identity
/// is read (a bounded read, never a whole-disc hash). Any doubt is `None`.
pub fn ps2_key_if_saved(store: &CheatStore, content: &Path) -> Option<GameKey> {
    let size = fs::symlink_metadata(content)
        .ok()
        .filter(|m| m.file_type().is_file())
        .map(|m| m.len())?;
    if !store.game_sizes().is_ok_and(|sizes| sizes.contains(&size)) {
        return None;
    }
    let disc = disc_key::identify(content, "ps2").ok()?;
    GameKey::of_disc(content, &disc).ok()
}

/// The PlayStation 2 disc `content`'s turned-on cheats, as PCSX2 applies
/// them in normal play: Cheat Finder keys a disc by its serial and
/// executable CRC (never a whole-disc hash), and so does this. Writes the
/// PNACH only when at least one cheat is used. `Ok(None)`: no cheat is on.
pub fn prepare_ps2(
    store: &CheatStore,
    store_root: &Path,
    content: &Path,
) -> Result<Option<Ps2PlayCheats>, String> {
    let disc = disc_key::identify(content, "ps2")?;
    let key = GameKey::of_disc(content, &disc)?;
    prepare_ps2_for(store, store_root, &key, &disc.canonical)
}

fn prepare_ps2_for(
    store: &CheatStore,
    store_root: &Path,
    key: &GameKey,
    canonical: &str,
) -> Result<Option<Ps2PlayCheats>, String> {
    let on: Vec<SavedCheat> = store.list(key)?.into_iter().filter(|c| c.enabled).collect();
    if on.is_empty() {
        return Ok(None);
    }
    let expected = pine::session::Expected::from_disc_key(canonical).ok_or(
        "this disc has no PlayStation 2 serial and executable CRC, so PCSX2 cannot be told \
         which game its cheats are for",
    )?;
    let mut play = Ps2PlayCheats {
        source: None,
        included: Vec::new(),
        left_out: Vec::new(),
    };
    let mut lines = Vec::new();
    for c in on {
        if c.profile != profiles::PCSX2_PROFILE_ID {
            play.left_out
                .push((c, "it was made for another machine".into()));
            continue;
        }
        match pine::pnach::to_pnach(&c) {
            Ok(managed) => {
                lines.extend(managed.patch_lines.iter().map(|l| l.as_str().to_owned()));
                play.included.push(c);
            }
            Err(why) => play.left_out.push((c, why)),
        }
    }
    if !play.included.is_empty() {
        let mut text = String::from("gametitle=Cheats turned on in EmuWiz\n");
        for line in lines {
            text.push_str(&line);
            text.push('\n');
        }
        let name = format!(
            "{}_{}.pnach",
            expected.serial.to_ascii_uppercase(),
            expected.crc.to_ascii_uppercase()
        );
        play.source = Some(write_play_file(store_root, &name, &text)?);
    }
    Ok(Some(play))
}

/// `<store>/play/<game sha256>.cht`, replaced whole (temp file, rename).
fn write_source(
    store_root: &Path,
    key: &GameKey,
    rule: &ExportRule,
    cheats: &[SavedCheat],
) -> Result<PathBuf, String> {
    let text = native_export::render_cht_in(rule, cheats, native_export::Use::Play);
    write_play_file(store_root, &format!("{}.cht", key.sha_hex()), &text)
}

/// `<store>/play/<name>`, replaced whole (temp file, rename).
fn write_play_file(store_root: &Path, name: &str, text: &str) -> Result<PathBuf, String> {
    let dir = store_root.join("play");
    real_dir(&dir)?;
    let target = dir.join(name);
    let temp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let io = |e: std::io::Error| format!("the cheats for Play could not be written: {e}");
    let _ = fs::remove_file(&temp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)
        .map_err(io)?;
    f.write_all(text.as_bytes()).map_err(io)?;
    f.sync_all().map_err(io)?;
    fs::rename(&temp, &target).map_err(io)?;
    Ok(target)
}

#[cfg(test)]
#[path = "play_cheats/tests.rs"]
mod tests;
