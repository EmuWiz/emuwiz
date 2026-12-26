//! Stage B (owner, 2026-12-02): Play with cheats behaves like normal Play,
//! including settings the person changes while playing. RetroArch runs on a
//! copy of their settings file (it must, so the launch's cheat folder never
//! reaches their own file). When RetroArch saves that copy, as it does on
//! exit for anyone who keeps "save configuration on exit" on, the settings
//! they changed are written to their own `retroarch.cfg` afterwards:
//!
//! - only keys their own file already has, whose value in the copy changed
//!   during play, never a key this launch owns (cheat folder, applied on
//!   load, save folders, save on exit) and never a value naming the launch's
//!   own folder;
//! - decided per setting (PANTHEON 2026-12-23, ORACLE): the value at launch,
//!   after play and in their file now. Now as at launch: written. Now as
//!   after play: already there. Different from both: changed meanwhile, by
//!   RetroArch elsewhere or by hand; the newer value stays and the value from
//!   play is kept aside for the person to choose ([`kept_aside`]);
//! - with a backup of their file first (EmuWiz's data folder, private), a
//!   last check that the file is still exactly as read, then one atomic
//!   replacement, read back.
//!
//! What a launch needs to finish this later is kept in its journal (the
//! launch folder's marker, [`pending`]), so an EmuWiz restart loses nothing
//! (owner 2026-12-23).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::super::cheat_launch_plan::RETROARCH_MANDATORY_KEYS;

/// Never written back, whatever happened during play (owner, 2026-12-02:
/// "Never persist temporary cheat settings, memory-access settings or EmuWiz
/// launch overrides"). The launch's own keys are excluded as well.
pub const NEVER_WRITTEN: &[&str] = &[
    // Cheats.
    "cheat_database_path",
    "apply_cheats_after_load",
    "apply_cheats_after_toggle",
    // Memory access and remote commands.
    "stdin_cmd_enable",
    "network_cmd_enable",
    "network_cmd_port",
    "network_remote_enable",
    "network_remote_base_port",
    // What EmuWiz sets for a launch ("--verbose" diagnostics rewrite
    // log_verbosity into the copy on exit).
    "config_save_on_exit",
    "log_verbosity",
    "savefile_directory",
    "savestate_directory",
    "system_directory",
    "savestate_auto_load",
    "auto_overrides_enable",
    "libretro_directory",
    "libretro_info_path",
];

/// Largest settings file handled (as for seeding).
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// What a write-back needs, fixed when the launch's copy is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsWriteback {
    /// The launch's copy RetroArch was given (`--config`).
    pub copy: PathBuf,
    /// The person's own settings file.
    pub real: PathBuf,
    /// The copy exactly as written for the launch.
    pub launched: String,
    /// SHA-256 of the person's file when the copy was made.
    pub real_sha256: [u8; 32],
    /// Keys the launch set itself (never written back).
    pub owned: Vec<String>,
    /// The launch's own folder (a value naming it is never written back).
    pub launch_root: PathBuf,
    /// Where the backup of the person's file goes.
    pub backup_dir: PathBuf,
    /// The launch's home folder (absolute, or `None` when unknown): RetroArch
    /// saves paths under it as `~/…`, which names the same folder and is not
    /// a change.
    pub home: Option<PathBuf>,
    /// Where a value from play that met a newer one is kept (private).
    pub kept_dir: PathBuf,
    /// The game, in the words the person knows it by.
    pub game: String,
    /// The override files RetroArch applies to THIS start (core, content
    /// folder and game `.cfg`, and the matching remaps), also those that do not
    /// exist yet: one the player saves during play lands on one of them. `None`
    /// (a journal from an earlier build, a core not known): every override
    /// under the configuration folder is looked at instead, which never writes
    /// a wrong value but also keeps a setting out of the main file that only
    /// another game overrides.
    pub override_paths: Option<Vec<PathBuf>>,
    /// The person had no settings file when the launch started (RetroArch
    /// writes one as it closes): the file is then created with what changed,
    /// never over one that appeared meanwhile, and there is no earlier file
    /// to restore (the backup is empty).
    pub absent_at_launch: bool,
    /// With no settings file at launch: the packaged settings RetroArch starts
    /// a new file from (`/etc/retroarch.cfg` of a native install), which the
    /// copy started from and the new file begins with; empty when there is
    /// none (or it could not be used).
    pub template: String,
}

/// The override files RetroArch applies to a start with this core (its
/// library name) and content, from the settings the launch was given
/// (`launched`): `<config folder>/<core>/<name>.cfg` and
/// `<remap folder>/<core>/<name>.rmp` for each of the names RetroArch builds
/// them from (the core's, the content folder's, the game's:
/// `retroarch_overrides::override_names`). A kind the launch's own settings
/// switch off (`auto_overrides_enable`, `auto_remaps_enable`) is not applied,
/// so it is not listed. Only a missing, empty or `default` folder setting
/// means the standard folder; one that is set but cannot be resolved (`:/…`,
/// `~user`, a relative path) gives `None`, and the careful rule over every
/// override applies: it is never guessed. `None` too when the core is not
/// known.
#[must_use]
pub fn override_paths_for(
    real: &Path,
    launched: &str,
    core: &str,
    content: &Path,
    home: Option<&Path>,
) -> Option<Vec<PathBuf>> {
    use crate::launch::retroarch_overrides::{expand_directory, override_names};
    if core.is_empty() {
        return None;
    }
    let all = values(launched);
    let get = |key: &str| {
        all.iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.trim().to_string())
    };
    let folder_of = |key: &str, fallback: Option<PathBuf>| match get(key) {
        None => fallback,
        Some(v) if v.is_empty() || v == "default" => fallback,
        Some(v) => expand_directory(&v, home).ok(),
    };
    // Not named: the folder beside the player's own settings file is
    // RetroArch's default for every installation EmuWiz picks (native under
    // XDG_CONFIG_HOME, or the Flatpak's own config folder), so it is the only
    // one looked at; another installation's folders never count.
    let config_dirs = [folder_of(
        "rgui_config_directory",
        real.parent().map(|p| p.join("config")),
    )?];
    let config_dir = config_dirs[0].clone();
    let remap_dir = folder_of("input_remapping_directory", Some(config_dir.join("remaps")))?;
    let off = |key: &str| get(key).is_some_and(|v| v == "false");
    let names: Vec<String> = override_names(core, content)
        .into_iter()
        .filter(|n| !n.is_empty() && !n.contains(['/', '\0']) && n != "." && n != "..")
        .collect();
    // The core's own folder is named like the core; a core name that cannot
    // be a folder's is not guessed at.
    if core.contains(['/', '\0']) || core == "." || core == ".." {
        return None;
    }
    let mut paths = Vec::new();
    if !off("auto_overrides_enable") {
        for dir in &config_dirs {
            for name in &names {
                paths.push(dir.join(core).join(format!("{name}.cfg")));
            }
        }
    }
    if !off("auto_remaps_enable") {
        for name in &names {
            paths.push(remap_dir.join(core).join(format!("{name}.rmp")));
        }
    }
    Some(paths)
}

/// A value with a leading `~/` (or a bare `~`) spelled out against `home`.
fn expanded(value: &str, home: Option<&Path>) -> String {
    match (home, value.strip_prefix('~')) {
        (Some(h), Some("")) => h.to_string_lossy().into_owned(),
        (Some(h), Some(rest)) if rest.starts_with('/') => {
            format!("{}{rest}", h.to_string_lossy().trim_end_matches('/'))
        }
        _ => value.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Writeback {
    /// RetroArch did not change any of the person's settings.
    NothingChanged,
    /// These settings were saved to the person's file; the backup is here.
    Saved { keys: Vec<String>, backup: PathBuf },
    /// These settings had a newer value in the person's file; that value
    /// stayed, and the one from play is kept aside in `file` for them to
    /// choose. `saved` (with its backup) were written as usual.
    KeptAside {
        saved: Vec<String>,
        backup: Option<PathBuf>,
        kept: Vec<String>,
        file: PathBuf,
    },
    /// Not written, and why (in words).
    NotSaved(String),
    /// `done` as usual, and some settings were left out (names only, see
    /// [`LeftOut`]).
    Partly { done: Box<Writeback>, left: LeftOut },
}

/// What a pass leaves out, besides what it saved or kept: names only, never a
/// value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// Settings a file with `#include` does not list itself were not added:
    /// they may be set there.
    pub include_held_back: bool,
    /// An account setting whose value in the file is another one than at
    /// launch: that value stayed, the one from play is never kept aside.
    pub newer_account: Vec<String>,
    /// Account settings (a sign-in, a stream key) that are different in the
    /// copy after play than in the person's file: never copied into it, only
    /// named.
    pub not_carried: Vec<String>,
    /// Settings an override (core, content folder, game, remap) lists whose
    /// value from play is not the override's: not guessed, the main file is
    /// left as it is.
    pub overridden: Vec<String>,
    /// An override could not be read, so nothing it might cover was added.
    pub override_unreadable: bool,
}

impl LeftOut {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.include_held_back
            && self.newer_account.is_empty()
            && self.not_carried.is_empty()
            && self.overridden.is_empty()
            && !self.override_unreadable
    }

    /// What was left out, in words: names only, never a value.
    #[must_use]
    pub fn words(&self) -> String {
        let mut said = Vec::new();
        if self.include_held_back {
            said.push(
                "Your RetroArch settings file reads another file (#include), so settings it \
                 does not list itself were not added to it."
                    .to_string(),
            );
        }
        if !self.newer_account.is_empty() {
            said.push(format!(
                "Your RetroArch settings had a different value for {}, so that value stayed.",
                self.newer_account.join(", ")
            ));
        }
        if !self.not_carried.is_empty() {
            said.push(format!(
                "An account setting changed in RetroArch ({}) was not copied into your settings \
                 file. If you meant to keep it, sign in again in RetroArch itself.",
                self.not_carried.join(", ")
            ));
        }
        if !self.overridden.is_empty() {
            said.push(format!(
                "{} {} set for this game, core or folder in a RetroArch override, so your own \
                 settings were not changed for {}.",
                named(&self.overridden),
                if self.overridden.len() == 1 {
                    "is"
                } else {
                    "are"
                },
                if self.overridden.len() == 1 {
                    "it"
                } else {
                    "them"
                },
            ));
        }
        if self.override_unreadable {
            said.push(
                "A RetroArch override file could not be read, so settings it might cover were \
                 not added."
                    .to_string(),
            );
        }
        said.join(" ")
    }

    fn wrap(self, done: Writeback) -> Writeback {
        if self.is_empty() || matches!(done, Writeback::NotSaved(_)) {
            return done;
        }
        Writeback::Partly {
            done: Box::new(done),
            left: self,
        }
    }
}

impl Writeback {
    /// For the receipt.
    pub fn words(&self) -> String {
        match self {
            Self::NothingChanged => "No RetroArch settings were changed during play.".into(),
            Self::Saved { keys, backup } => format!(
                "Your RetroArch settings were saved ({}); the file as it was is kept at {}.",
                named(keys),
                backup.display()
            ),
            Self::KeptAside { saved, kept, .. } => {
                let mut said = String::new();
                if !saved.is_empty() {
                    said.push_str(&format!(
                        "Your RetroArch settings were saved ({}). ",
                        named(saved)
                    ));
                }
                said.push_str(&format!(
                    "Your RetroArch settings had a newer value for {}, so that value stayed and the \
                     one from play is kept for you to choose.",
                    kept.join(", ")
                ));
                said
            }
            Self::NotSaved(why) => format!("Settings changed during play were not saved: {why}."),
            Self::Partly { done, left } => {
                // "Nothing changed" is not said next to a setting that was
                // left out.
                let said = match **done {
                    Self::NothingChanged => String::new(),
                    _ => format!("{} ", done.words()),
                };
                format!("{said}{}", left.words()).trim().to_string()
            }
        }
    }
}

/// Setting names for a sentence: all of them when few, else the first few
/// and the number of the rest. Names only, never a value.
fn named(keys: &[String]) -> String {
    const SHOWN: usize = 6;
    if keys.len() <= SHOWN {
        keys.join(", ")
    } else {
        format!(
            "{}, and {} more",
            keys[..SHOWN].join(", "),
            keys.len() - SHOWN
        )
    }
}

/// `sha256` of bytes.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn read_regular(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{e}"))?;
    if !meta.file_type().is_file() {
        return Err("it is not a plain file".into());
    }
    if meta.len() > MAX_BYTES {
        return Err("it is larger than EmuWiz handles".into());
    }
    fs::read(path).map_err(|e| format!("{e}"))
}

fn key_of(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with('#') {
        return None;
    }
    t.split_once('=')
        .map(|(k, _)| k.trim())
        .filter(|k| !k.is_empty())
}

fn value_of(line: &str) -> Option<String> {
    let (_, v) = line.split_once('=')?;
    let v = v.trim();
    Some(match v.strip_prefix('"').and_then(|r| r.split_once('"')) {
        Some((inner, _)) => inner.to_string(),
        None => v.split('#').next().unwrap_or("").trim().to_string(),
    })
}

/// Last value of each key.
fn values(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let (Some(k), Some(v)) = (key_of(line), value_of(line)) else {
            continue;
        };
        match out.iter_mut().find(|(ok, _)| ok == k) {
            Some(slot) => slot.1 = v,
            None => out.push((k.to_string(), v)),
        }
    }
    out
}

/// Settings play changed in the copy that the person's file has, not owned
/// by the launch, not naming the launch's folder, writable as a quoted value:
/// (key, value after play).
fn played(w: &SettingsWriteback, copy_now: &str, real: &str) -> Vec<(String, String)> {
    scan(w, copy_now, real).0
}

/// [`played`], and what was left out on the way (see [`LeftOut`]; the
/// `newer_account` part is filled in later, by [`decide`]).
///
/// Two kinds are taken. Changed during play, in the person's file. Or added:
/// a setting the person's file did not have at launch (a short or
/// hand-written file) and RetroArch saved into the copy with a value; the
/// program saves every setting into the file it is given, as it does by
/// itself in an ordinary play, so the value from the copy is what it would
/// have written. "At launch" is the launch text, not the file now: a setting
/// the file got meanwhile is still found, and [`decide`] says what to do.
/// A setting with no value is nothing to add.
///
/// A setting an override lists (core, content folder, game, remap) is never
/// taken: RetroArch loads the override over the main file, and a value
/// written on exit can be the override's, not the player's. The same value
/// as the override's: left alone, nothing said. Another value: not guessed,
/// the main file stays as it is and the name is said. An override that cannot
/// be read: nothing is added (nothing it might cover can be told apart).
fn scan(w: &SettingsWriteback, copy_now: &str, real: &str) -> (Vec<(String, String)>, LeftOut) {
    let before = values(&w.launched);
    let real_keys = values(real);
    let includes = uses_include(real);
    let overrides = Overrides::read(w, copy_now);
    let root = w.launch_root.to_string_lossy();
    let mut left = LeftOut::default();
    let taken = values(copy_now)
        .into_iter()
        .filter(|(k, v)| {
            let writable = !w.owned.iter().any(|o| o == k)
                && !RETROARCH_MANDATORY_KEYS.contains(&k.as_str())
                && !NEVER_WRITTEN.contains(&k.as_str())
                && !v.contains(root.as_ref())
                && !expanded(v, w.home.as_deref()).contains(root.as_ref())
                // `~` with no known home could name any folder, the launch's
                // own included: never written.
                && (w.home.is_some() || !v.starts_with('~'))
                && !v.contains('"')
                && !v.contains('\n')
                // A value that was not valid text (read with a replacement
                // character) would be written garbled: skipped.
                && !v.contains('\u{fffd}');
            if !writable {
                return false;
            }
            // An account value is never copied from the launch copy into the
            // person's file, and the settings as launched do not hold it
            // either: a difference is only named.
            if account_like(k) {
                let differs = match real_keys.iter().find(|(rk, _)| rk == k) {
                    Some((_, rv)) => !same(w, rv, v),
                    None => !v.is_empty(),
                };
                if differs && !left.not_carried.contains(k) {
                    left.not_carried.push(k.clone());
                }
                return false;
            }
            let changed = before.iter().any(|(bk, bv)| bk == k && !same(w, bv, v))
                && real_keys.iter().any(|(rk, _)| rk == k);
            let added = !v.is_empty() && !before.iter().any(|(bk, _)| bk == k);
            if !changed && !added {
                return false;
            }
            if let Some(from_overrides) = overrides.values_of(k) {
                if !from_overrides.iter().any(|o| same(w, o, v)) && !left.overridden.contains(k) {
                    left.overridden.push(k.clone());
                }
                return false;
            }
            if changed {
                return true;
            }
            if overrides.unreadable {
                left.override_unreadable = true;
                return false;
            }
            if includes {
                left.include_held_back = true;
                return false;
            }
            true
        })
        .collect();
    (taken, left)
}

/// The settings the overrides list. With this start's own files known
/// (`override_paths`) only those are read, also ones that do not exist yet.
/// Otherwise (an older journal, a core or folder that cannot be resolved) the
/// careful fallback reads every `.cfg` and `.rmp` under the configuration
/// folder, every core's and every game's: a setting any of them lists is
/// never added by this play. Read-only, bounded.
struct Overrides {
    keys: Vec<(String, Vec<String>)>,
    /// A file or folder that exists could not be read (or is too big).
    unreadable: bool,
    /// The player's own settings file: never an override, also when the
    /// configuration folder RetroArch was pinned to is the folder it is in.
    own_file: Option<PathBuf>,
    /// EmuWiz's own folders (this launch's, the backups, the kept-aside
    /// values): full copies of the settings live there, and they are no
    /// overrides, also when the configuration folder RetroArch was pinned to
    /// is a folder above them.
    skip_dirs: Vec<PathBuf>,
}

impl Overrides {
    const MAX_FILES: usize = 3000;
    const MAX_DEPTH: usize = 3;
    const MAX_FILE: u64 = 1024 * 1024;

    fn read(w: &SettingsWriteback, copy_now: &str) -> Self {
        let mut me = Self {
            keys: Vec::new(),
            unreadable: false,
            own_file: Some(w.real.clone()),
            skip_dirs: vec![
                w.launch_root.clone(),
                w.backup_dir.clone(),
                w.kept_dir.clone(),
            ],
        };
        // This start's own files, when they are known.
        if let Some(paths) = &w.override_paths {
            for path in paths {
                me.read_file(path);
            }
            return me;
        }
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(parent) = w.real.parent() {
            dirs.push(parent.join("config"));
        }
        // Where the copy says the configuration folder is (RetroArch writes
        // the folder it used).
        if let Some((_, folder)) = values(copy_now)
            .into_iter()
            .find(|(k, _)| k == "rgui_config_directory")
        {
            let folder = PathBuf::from(expanded(&folder, w.home.as_deref()));
            if folder.is_absolute()
                && !folder.starts_with(&w.launch_root)
                && !dirs.contains(&folder)
            {
                dirs.push(folder);
            }
        }
        let mut seen = 0usize;
        for dir in dirs {
            me.walk(&dir, 0, &mut seen);
        }
        me
    }

    fn walk(&mut self, dir: &Path, depth: usize, seen: &mut usize) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                self.unreadable = true;
                return;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                self.unreadable = true;
                continue;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                self.unreadable = true;
                continue;
            };
            if meta.file_type().is_dir() {
                if self.skip_dirs.iter().any(|skip| path.starts_with(skip)) {
                    continue;
                }
                if depth < Self::MAX_DEPTH {
                    self.walk(&path, depth + 1, seen);
                } else {
                    self.unreadable = true;
                }
                continue;
            }
            let is_override = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("cfg") || e.eq_ignore_ascii_case("rmp"));
            // RetroArch's overrides are in a folder named after the core
            // (`<config>/<core>/<name>.cfg`), never loose in the configuration
            // folder itself: a copy of the settings file lying beside the
            // original is not one. The player's own file is skipped too, also
            // when it is reached another way.
            if !is_override || depth == 0 || self.own_file.as_deref() == Some(path.as_path()) {
                continue;
            }
            *seen += 1;
            if *seen > Self::MAX_FILES {
                self.unreadable = true;
                continue;
            }
            self.read_file(&path);
        }
    }

    /// One override file: absent is fine (it may not exist), present but not
    /// readable as a small plain file is "unreadable".
    fn read_file(&mut self, path: &Path) {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                self.unreadable = true;
                return;
            }
        };
        if !meta.file_type().is_file() || meta.len() > Self::MAX_FILE {
            self.unreadable = true;
            return;
        }
        match fs::read(path) {
            Ok(bytes) => {
                for (k, v) in values(&String::from_utf8_lossy(&bytes)) {
                    match self.keys.iter_mut().find(|(ok, _)| *ok == k) {
                        Some(slot) => slot.1.push(v),
                        None => self.keys.push((k, vec![v])),
                    }
                }
            }
            Err(_) => self.unreadable = true,
        }
    }

    fn values_of(&self, key: &str) -> Option<&Vec<String>> {
        self.keys.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

/// Whether the file reads another one (`#include "…"`), where a setting it
/// does not list itself may be set.
fn uses_include(text: &str) -> bool {
    text.lines().any(|l| {
        let l = l.trim_start();
        l.starts_with("#include") || l.starts_with("#reference")
    })
}

/// Settings that hold, or may hold, an account, a password, a key or an
/// address with one in it. Saved like any other
/// (a sign-in typed during play must not be lost), but a newer value in the
/// person's file is never put in a kept-aside file: only the name is said.
/// Their value is never shown or logged.
fn account_like(key: &str) -> bool {
    [
        "password",
        "token",
        "secret",
        "username",
        "stream_key",
        "api_key",
        "apikey",
        "access_key",
        "login",
        "credential",
        "passwd",
        "passphrase",
        "auth",
        "private",
        // Addresses that can carry a key or an account (a streaming or
        // service address, the cloud sync settings).
        "_url",
        "cloud_sync",
    ]
    .iter()
    .any(|word| key.contains(word))
}

fn same(w: &SettingsWriteback, a: &str, b: &str) -> bool {
    expanded(a, w.home.as_deref()) == expanded(b, w.home.as_deref())
}

/// The settings to write: changed in the copy, present in the person's file
/// with another value than the one from play (see [`played`]).
pub fn changed(w: &SettingsWriteback, copy_now: &str, real: &str) -> Vec<(String, String)> {
    let now = values(real);
    played(w, copy_now, real)
        .into_iter()
        .filter(|(k, v)| {
            let found = now.iter().find(|(rk, _)| rk == k);
            found.is_none_or(|(_, rv)| !same(w, rv, v))
        })
        .collect()
}

/// One setting's three values: at launch, after play, in the file now.
enum Decision {
    Write,
    AlreadyThere,
    Newer { at_launch: String },
}

fn decide(w: &SettingsWriteback, key: &str, after_play: &str, real: &str) -> Decision {
    let last = |text: &str| {
        values(text)
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    };
    let (at_launch, now) = (last(&w.launched), last(real));
    match (&at_launch, &now) {
        (_, Some(now)) if same(w, now, after_play) => Decision::AlreadyThere,
        (None, None) => Decision::Write,
        (Some(at), Some(now)) if same(w, now, at) => Decision::Write,
        _ => Decision::Newer {
            at_launch: at_launch.unwrap_or_default(),
        },
    }
}

/// How often the file is read again when it changed between reading and
/// replacing it, before the step is left for the next try.
const ATTEMPTS: usize = 3;

/// One exclusive lock per settings FILE (not per launch): two waiting
/// launches, two windows, the in-session write-back and the Home choice all
/// change the same file, so each whole pass (read, decide, write) runs under
/// it. Released when dropped or when the process ends.
pub(crate) struct SettingsLock {
    file: fs::File,
}

impl Drop for SettingsLock {
    fn drop(&mut self) {
        unlock(&self.file);
    }
}

/// Lets a file lock go for every copy of `file`. Closing it is not enough: a
/// program being started by another thread at that moment holds a copy until
/// it runs, and the lock would last as long, so the next look would take the
/// launch or the settings for busy.
fn unlock(file: &fs::File) {
    // SAFETY: a valid open descriptor; flock has no other preconditions.
    unsafe { libc::flock(std::os::unix::io::AsRawFd::as_raw_fd(file), libc::LOCK_UN) };
}

/// Takes the lock for `real` (the player's settings file); the lock files
/// live in EmuWiz's own data folder `data_dir`. Waits a short while for
/// another pass; `Err` says why it could not be taken (nothing is written).
pub(crate) fn lock_settings_file(data_dir: &Path, real: &Path) -> Result<SettingsLock, String> {
    use std::os::unix::ffi::OsStrExt;
    let dir = data_dir.join("settings-locks");
    fs::create_dir_all(&dir).map_err(|e| format!("the settings lock folder: {e}"))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let digest = Sha256::digest(real.as_os_str().as_bytes());
    let name: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(format!("{name}.lock")))
        .map_err(|e| format!("the settings lock file: {e}"))?;
    for _ in 0..100 {
        // SAFETY: a valid open descriptor; flock has no other preconditions.
        let held = unsafe {
            libc::flock(
                std::os::unix::io::AsRawFd::as_raw_fd(&file),
                libc::LOCK_EX | libc::LOCK_NB,
            )
        } == 0;
        if held {
            return Ok(SettingsLock { file });
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err("another save of these settings is in progress".into())
}

/// Whether the launch's copy holds no setting a write-back could save,
/// whatever the person's file says: that file only ever narrows what
/// [`played`] finds, so the launch's own start stands in for it. RetroArch
/// writing its settings anew (more keys, another order, `~/`) is no change.
/// `false` when the copy cannot be read safely (a link, too large, gone, not
/// text): then nothing is known. Asked only once this launch's RetroArch is
/// proven closed.
pub(super) fn unchanged_since_launch(w: &SettingsWriteback) -> bool {
    read_regular(&w.copy)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .is_some_and(|now| played(w, &now, &w.launched).is_empty())
}

/// Runs the write-back once (after this launch's RetroArch is proven
/// closed, and no RetroArch is open on the person's own settings). Running
/// it again after it finished changes nothing.
pub fn write_back(w: &SettingsWriteback) -> Writeback {
    write_back_checked(w, &|| Ok(()))
}

/// [`write_back`], with a check made again once the lock is held: the lock
/// can wait for another pass, and RetroArch may have been opened meanwhile.
/// `Err(why)`: nothing is written.
pub fn write_back_checked(
    w: &SettingsWriteback,
    still_safe: &dyn Fn() -> Result<(), String>,
) -> Writeback {
    let Some(data_dir) = w.kept_dir.parent() else {
        return Writeback::NotSaved("EmuWiz's data folder could not be found".into());
    };
    let _lock = match lock_settings_file(data_dir, &w.real) {
        Ok(lock) => lock,
        Err(why) => return Writeback::NotSaved(why),
    };
    if let Err(why) = still_safe() {
        return Writeback::NotSaved(why);
    }
    write_back_locked(w)
}

fn write_back_locked(w: &SettingsWriteback) -> Writeback {
    let mut left = LeftOut::default();
    let done = write_back_core(w, &mut left);
    // Said once per settings file: the same sentence after every play would
    // be noise, and nothing the person can do about it changes the next one.
    if left.include_held_back && !matches!(done, Writeback::NotSaved(_)) && !first_time_told(w) {
        left.include_held_back = false;
    }
    left.wrap(done)
}

/// Whether the person has not yet been told that this settings file reads
/// another one (a private marker in EmuWiz's data folder, one per file).
/// Any trouble with the marker counts as "not told yet".
fn first_time_told(w: &SettingsWriteback) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(data_dir) = w.kept_dir.parent() else {
        return true;
    };
    let dir = data_dir.join("settings-told");
    if fs::create_dir_all(&dir).is_err() {
        return true;
    }
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let digest = Sha256::digest(w.real.as_os_str().as_bytes());
    let name: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(format!("{name}.include")))
    {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::AlreadyExists,
    }
}

fn write_back_core(w: &SettingsWriteback, left: &mut LeftOut) -> Writeback {
    let copy_now = match read_regular(&w.copy) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(why) => {
            return Writeback::NotSaved(format!("the launch's copy could not be read ({why})"));
        }
    };
    if copy_now == w.launched {
        return Writeback::NothingChanged;
    }
    for _ in 0..ATTEMPTS {
        let real_bytes = match read_real(w) {
            Ok(b) => b,
            Err(why) => {
                return Writeback::NotSaved(format!(
                    "your settings file could not be read ({why})"
                ));
            }
        };
        let Ok(real) = String::from_utf8(real_bytes.clone()) else {
            return Writeback::NotSaved("your settings file is not text".into());
        };
        let mut write = Vec::new();
        let mut kept = Vec::new();
        let (taken, found) = scan(w, &copy_now, &real);
        *left = found;
        for (key, after_play) in taken {
            match decide(w, &key, &after_play, &real) {
                Decision::Write => write.push((key, after_play)),
                Decision::AlreadyThere => {}
                // An account value is never put in a kept-aside file.
                Decision::Newer { .. } if account_like(&key) => left.newer_account.push(key),
                Decision::Newer { at_launch } => kept.push(KeptValue {
                    key,
                    value_from_game: after_play,
                    value_at_launch: at_launch,
                }),
            }
        }
        if write.is_empty() && kept.is_empty() {
            return Writeback::NothingChanged;
        }
        let names = |list: &[KeptValue]| list.iter().map(|k| k.key.clone()).collect::<Vec<_>>();
        if write.is_empty() {
            return match keep_aside(w, kept.clone()) {
                Ok(file) => Writeback::KeptAside {
                    saved: Vec::new(),
                    backup: None,
                    kept: names(&kept),
                    file,
                },
                Err(why) => {
                    Writeback::NotSaved(format!("a newer value could not be kept aside ({why})"))
                }
            };
        }
        // A settings file the person made read-only is theirs to keep so:
        // renaming over it would replace it anyway. Nothing is written and the
        // change stays waiting.
        if !is_absent(&w.real)
            && fs::metadata(&w.real).is_ok_and(|m| m.permissions().mode() & 0o200 == 0)
        {
            return Writeback::NotSaved(
                "your settings file is write-protected, so EmuWiz leaves it as it is; the change stays waiting until it can be written"
                    .into(),
            );
        }
        // A file that is not there has nothing to back up: the way back is
        // an empty file.
        let backed_up: &[u8] = if is_absent(&w.real) { &[] } else { &real_bytes };
        let backup = match keep_backup(&w.backup_dir, backed_up) {
            Ok(p) => p,
            Err(why) => return Writeback::NotSaved(format!("no backup could be made ({why})")),
        };
        let text = with_values(&real, &write);
        // The last check: still exactly what was read, or read it again.
        match read_real(w) {
            Ok(b) if b == real_bytes => {}
            Ok(_) => continue,
            Err(why) => {
                return Writeback::NotSaved(format!(
                    "your settings file could not be read ({why})"
                ));
            }
        }
        let file = if kept.is_empty() {
            None
        } else {
            match keep_aside(w, kept.clone()) {
                Ok(file) => Some(file),
                Err(why) => {
                    return Writeback::NotSaved(format!(
                        "a newer value could not be kept aside ({why})"
                    ));
                }
            }
        };
        let written = if is_absent(&w.real) {
            create_new(&w.real, text.as_bytes())
        } else {
            replace(&w.real, text.as_bytes())
        };
        if let Err(why) = written {
            return Writeback::NotSaved(format!("your settings file could not be written ({why})"));
        }
        let saved = write.into_iter().map(|(k, _)| k).collect();
        return match read_regular(&w.real) {
            Ok(b) if b == text.as_bytes() => match file {
                None => Writeback::Saved {
                    keys: saved,
                    backup,
                },
                Some(file) => Writeback::KeptAside {
                    saved,
                    backup: Some(backup),
                    kept: names(&kept),
                    file,
                },
            },
            _ => Writeback::NotSaved(format!(
                "your settings file did not read back as written; the file as it was is kept at {}",
                backup.display()
            )),
        };
    }
    Writeback::NotSaved(
        "your settings file kept changing while EmuWiz saved them; it tries again".into(),
    )
}

/// `real` with each of `keys` set to its value (lines of other keys, and
/// comments, as they were).
fn with_values(real: &str, keys: &[(String, String)]) -> String {
    let mut text = String::with_capacity(real.len());
    let mut done: Vec<&str> = Vec::new();
    for line in real.split_inclusive('\n') {
        let replaced = key_of(line)
            .and_then(|k| keys.iter().find(|(ck, _)| ck == k))
            .map(|(k, v)| {
                done.push(k);
                format!("{k} = \"{v}\"\n")
            });
        text.push_str(replaced.as_deref().unwrap_or(line));
    }
    // Settings the file did not have go at the end, after its own lines and
    // comments.
    for (k, v) in keys.iter().filter(|(k, _)| !done.contains(&k.as_str())) {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("{k} = \"{v}\"\n"));
    }
    text
}

/// The settings with every account line (password, token, user name, stream
/// key, service address: [`account_like`]) taken out and replaced by a
/// comment naming the key, so no sign-in is ever kept in a backup. Everything
/// else is byte for byte as it was. The live file keeps its own values; a
/// manual put-back of a backup must leave those lines of the live file alone.
pub(crate) fn without_accounts(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        let text = String::from_utf8_lossy(line);
        match key_of(&text).filter(|key| account_like(key)) {
            Some(key) => {
                out.extend_from_slice(
                    format!("# {key}: left out of this backup by EmuWiz (an account value)\n")
                        .as_bytes(),
                );
            }
            None => out.extend_from_slice(line),
        }
    }
    out
}

/// A backup put back over the live file: each account line [`without_accounts`]
/// left out comes back with the value the live file has now, and an account
/// line only the live file has stays. Nobody is signed out or in by a restore.
pub(crate) fn with_live_accounts(backup: &[u8], live: &[u8]) -> Vec<u8> {
    let live_lines: Vec<(String, &[u8])> = live
        .split_inclusive(|b| *b == b'\n')
        .filter_map(|line| {
            let text = String::from_utf8_lossy(line);
            key_of(&text)
                .filter(|key| account_like(key))
                .map(|key| (key.to_string(), line))
        })
        .collect();
    let mut out = Vec::with_capacity(backup.len());
    let mut used: Vec<String> = Vec::new();
    for line in backup.split_inclusive(|b| *b == b'\n') {
        let text = String::from_utf8_lossy(line);
        let left_out = text
            .strip_prefix("# ")
            .and_then(|rest| rest.split_once(": left out of this backup by EmuWiz"))
            .map(|(key, _)| key.to_string());
        match left_out {
            Some(key) => {
                if let Some((_, live_line)) = live_lines.iter().find(|(k, _)| *k == key) {
                    out.extend_from_slice(live_line);
                    if !live_line.ends_with(b"\n") {
                        out.push(b'\n');
                    }
                    used.push(key);
                }
            }
            None => out.extend_from_slice(line),
        }
    }
    for (key, line) in &live_lines {
        let already = out
            .split(|b| *b == b'\n')
            .any(|l| key_of(&String::from_utf8_lossy(l)) == Some(key.as_str()));
        if !used.contains(key) && !already {
            if !out.is_empty() && !out.ends_with(b"\n") {
                out.push(b'\n');
            }
            out.extend_from_slice(line);
        }
    }
    out
}

/// What one pass over the old settings backups did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BackupClean {
    /// Backups that held a sign-in and now do not.
    pub cleaned: usize,
    /// Backups left as they were because something was unclear (names only).
    pub left: Vec<String>,
    /// Backups younger than [`CLEAN_MIN_AGE`], left for the next start.
    pub postponed: usize,
}

/// A backup younger than this is left for the next start: an older EmuWiz
/// still open from before the upgrade writes its backups in place, and a file
/// caught half-written must not be replaced by a truncated copy.
pub const CLEAN_MIN_AGE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Old backups of dev.10.6 kept the player's sign-in. Once, and again harmlessly:
/// every `retroarch-<secs>-<n>.cfg` EmuWiz made in `dir` (regular files only,
/// never a link) that holds account lines is rewritten through
/// [`without_accounts`]: the cleaned copy is written beside it, read back,
/// checked to differ only in the account lines, and only then renamed over the
/// original, keeping its date and mode 0600. Anything unclear is left as it is
/// and named. A leftover temp file of an earlier cut-off run is removed.
pub fn clean_old_backups(dir: &Path) -> BackupClean {
    clean_old_backups_older_than(dir, CLEAN_MIN_AGE)
}

/// [`clean_old_backups`] leaving backups younger than `min_age` alone. Does
/// nothing when `dir` itself is a link or not a folder.
pub fn clean_old_backups_older_than(dir: &Path, min_age: std::time::Duration) -> BackupClean {
    let mut report = BackupClean::default();
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_dir()) {
        return report;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return report;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if let Some(stale) = name
            .strip_prefix('.')
            .and_then(|n| n.strip_suffix(".cleaning"))
        {
            if our_backup_name(stale) {
                let _ = fs::remove_file(entry.path());
            }
            continue;
        }
        if !our_backup_name(&name) {
            continue;
        }
        match clean_one(&entry.path(), &name, min_age, &mut report.postponed) {
            Ok(true) => report.cleaned += 1,
            Ok(false) => {}
            Err(()) => report.left.push(name),
        }
    }
    report.left.sort();
    report
}

fn our_backup_name(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("retroarch-")
        .and_then(|n| n.strip_suffix(".cfg"))
    else {
        return false;
    };
    let mut parts = rest.split('-');
    let digits =
        |s: Option<&str>| s.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    digits(parts.next()) && digits(parts.next()) && parts.next().is_none()
}

/// `Ok(true)`: cleaned; `Ok(false)`: nothing to clean; `Err`: left, unclear.
fn clean_one(
    path: &Path,
    name: &str,
    min_age: std::time::Duration,
    postponed: &mut usize,
) -> Result<bool, ()> {
    let meta = fs::symlink_metadata(path).map_err(|_| ())?;
    if !meta.file_type().is_file() || meta.len() > 8 * 1024 * 1024 {
        return Err(());
    }
    // Too young (or a date in the future): the next start looks again.
    let young = meta.modified().ok().is_none_or(|m| {
        m.elapsed().is_ok_and(|age| age < min_age) || m > std::time::SystemTime::now()
    });
    if young {
        *postponed += 1;
        return Ok(false);
    }
    let original = fs::read(path).map_err(|_| ())?;
    let cleaned = without_accounts(&original);
    if cleaned == original {
        return Ok(false);
    }
    // Everything but the account lines must be unchanged.
    let not_account = |bytes: &[u8]| -> Vec<Vec<u8>> {
        bytes
            .split_inclusive(|b| *b == b'\n')
            .filter(|line| {
                let text = String::from_utf8_lossy(line);
                !key_of(&text).is_some_and(account_like)
                    && !text.contains(": left out of this backup by EmuWiz")
            })
            .map(<[u8]>::to_vec)
            .collect()
    };
    if not_account(&original) != not_account(&cleaned) {
        return Err(());
    }
    let temp = path.with_file_name(format!(".{name}.cleaning"));
    let _ = fs::remove_file(&temp);
    let written = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)?;
        f.write_all(&cleaned)?;
        f.sync_all()?;
        if let Ok(modified) = meta.modified() {
            f.set_modified(modified)?;
        }
        Ok(())
    })();
    let verified = written.is_ok() && fs::read(&temp).is_ok_and(|back| back == cleaned);
    if !verified || fs::rename(&temp, path).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(());
    }
    Ok(true)
}

fn keep_backup(dir: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let bytes = &without_accounts(bytes);
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    if fs::symlink_metadata(dir)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("the backup folder is a link".into());
    }
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for n in 0..100u32 {
        let path = dir.join(format!("retroarch-{secs}-{n}.cfg"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path);
        match file {
            Ok(mut f) => {
                f.write_all(bytes).map_err(|e| e.to_string())?;
                f.sync_all().map_err(|e| e.to_string())?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("no free backup name".into())
}

/// Temp file beside `path` (same permissions), then rename over it.
/// The person's settings file as it is now. A file that is not there counts
/// as empty only when it was not there at launch either.
fn read_real(w: &SettingsWriteback) -> Result<Vec<u8>, String> {
    if w.absent_at_launch && is_absent(&w.real) {
        return Ok(w.template.clone().into_bytes());
    }
    read_regular(&w.real)
}

fn is_absent(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Creates `path` with `bytes`, and never replaces a file that is there (or
/// appeared a moment ago): the new content is written beside it and linked
/// into place, which fails when the name is taken.
fn create_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    let name = path.file_name().ok_or("no name")?.to_string_lossy();
    let temp = dir.join(format!(".{name}.emuwiz-new"));
    if fs::symlink_metadata(&temp).is_ok_and(|m| m.file_type().is_file()) {
        let _ = fs::remove_file(&temp);
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let done = f
        .write_all(bytes)
        .and_then(|()| f.sync_all())
        .and_then(|()| fs::hard_link(&temp, path));
    let _ = fs::remove_file(&temp);
    done.map_err(|e| e.to_string())
}

fn replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    let name = path.file_name().ok_or("no name")?.to_string_lossy();
    let mode = fs::symlink_metadata(path)
        .map(|m| m.permissions().mode() & 0o7777)
        .unwrap_or(0o600);
    // One name per file (every caller holds the settings lock): a copy a
    // killed pass left is replaced, so none piles up.
    let temp = dir.join(format!(".{name}.emuwiz-new"));
    if fs::symlink_metadata(&temp).is_ok_and(|m| m.file_type().is_file()) {
        let _ = fs::remove_file(&temp);
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let done = f
        .write_all(bytes)
        .and_then(|()| f.sync_all())
        .and_then(|()| fs::rename(&temp, path));
    if let Err(e) = done {
        let _ = fs::remove_file(&temp);
        return Err(e.to_string());
    }
    Ok(())
}

#[path = "settings_writeback/kept_aside.rs"]
pub mod kept_aside;
#[path = "settings_writeback/pending.rs"]
pub mod pending;

use kept_aside::{KeptValue, keep_aside};

#[cfg(test)]
#[path = "settings_writeback/tests.rs"]
mod tests;
