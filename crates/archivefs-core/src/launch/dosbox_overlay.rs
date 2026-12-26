//! A private, writable layer over a linked DOS game folder.
//!
//! A DOS game writes its saves and settings into its own folder. A linked
//! game's folder is an original that EmuWiz never changes, so DOSBox is shown
//! a merged view instead: the real folder underneath, read-only, and one
//! folder per game under EmuWiz's own data folder on top. Everything the game
//! writes, changes or deletes lands in that top folder and is there again the
//! next time the game is played. The original keeps its listing, sizes, times
//! and bytes.
//!
//! The merged view is the kernel's own overlay filesystem, mounted without
//! privileges inside a private user and mount namespace that exists only for
//! that DOSBox session ([`wrap_in_overlay`]). Nothing is copied.
//!
//! # Layout
//!
//! `<data folder>/dos-overlays/<key>/`, where `<key>` is the first 16 hex
//! digits of the SHA-256 of the library path of the game folder:
//!
//! - `upper/`   what the game changed (the player's progress);
//! - `work/`    the overlay's own scratch folder (same filesystem as `upper`);
//! - `lower/`, `merged/` empty mount points, used only inside the session's
//!   private namespace;
//! - `row.txt`  which game this belongs to: the library path, the real folder
//!   (path, device and inode) and the SHA-256 of its `dosbox.conf`;
//! - `journal.log` one line for everything EmuWiz did to this folder.
//!
//! # Progress follows the game
//!
//! The library path alone would lose the player's progress when the game is
//! renamed or moved in the library. So a layer is found again by what it
//! belongs to: the same real folder (same path, or same device and inode), or
//! the same library path with the same `dosbox.conf`. A layer that belongs to
//! a different game is never used: it is set aside under a new name, never
//! deleted. "Reset this game's changes" moves `upper/` aside the same way.

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::dat::rename_apply::{NoClobberError, rename_noreplace};
use crate::launch::process_spawn::PreparedProcessCommand;
use crate::memory_card_inventory::restore_guard::{
    CardLeaseAttempt, CardWriteLease, LeasePatience,
};
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider, ResolvedSaveGame,
};

/// The only places the pre-step's programs are looked for. Never searched on
/// `PATH`.
pub const ENV_PATH: &str = "/usr/bin/env";
pub const UNSHARE_PATH: &str = "/usr/bin/unshare";
pub const SHELL_PATH: &str = "/usr/bin/sh";
/// Named inside [`MOUNT_SCRIPT`] as well; a test keeps the two the same.
pub const MOUNT_PATH: &str = "/usr/bin/mount";

/// The whole pre-step, run by [`SHELL_PATH`] as root of a private user
/// namespace, before the sandbox. It is a constant: no path, name or option
/// is ever written into it. The four folders arrive as positional parameters
/// and are only ever used quoted. `set -eu` ends it with a failure at the
/// first step that fails, so the sandbox is never started over anything but
/// the merged view.
pub const MOUNT_SCRIPT: &str = r#"set -eu
real="$1"
lower="$2"
options="$3"
merged="$4"
shift 4
/usr/bin/mount --bind -- "$real" "$lower"
/usr/bin/mount -o remount,bind,ro -- "$lower"
/usr/bin/mount -t overlay -o "$options" -- overlay "$merged"
exec "$@"
"#;

const RECORD_FILE: &str = "row.txt";
const JOURNAL_FILE: &str = "journal.log";
const MECHANISM_FILE: &str = "mechanism.txt";
/// EmuWiz's kept copy of the game folder (see `dosbox_folder_copy`).
const COPY_FOLDER: &str = super::dosbox_folder_copy::COPY_FOLDER;
const STORE_FOLDER: &str = "dos-overlays";

/// The four folders of one mounted layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayMount {
    /// The original game folder. Bound read-only; never the upper layer.
    pub real: PathBuf,
    pub lower: PathBuf,
    pub upper: PathBuf,
    pub work: PathBuf,
    pub merged: PathBuf,
}

/// Why `path` cannot be named in the overlay's option string, or `None`. The
/// kernel and `mount` split that string at commas and colons and treat
/// backslashes and quotes specially. Only EmuWiz's own folders are named
/// there; the game's folder never is.
fn option_refusal(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    text.chars()
        .any(|c| matches!(c, ',' | ':' | '\\' | '"') || c.is_control())
        .then(|| {
            format!(
                "EmuWiz's data folder path {text} contains a comma, colon, backslash, quote or \
                 control character, which an overlay cannot be given"
            )
        })
}

pub(super) fn absolute_and_plain(path: &Path, what: &str) -> Result<(), String> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(format!(
            "{what} {} is not a plain absolute path",
            path.display()
        ));
    }
    Ok(())
}

/// Puts the pre-step in front of `sandbox` (the complete bubblewrap command):
/// `env -i unshare --user --map-root-user --mount --propagation private --
/// sh -c <MOUNT_SCRIPT> emuwiz-dos-overlay <real> <lower> <options> <merged>
/// <sandbox...>`. Pure: nothing is created, mounted or started here.
pub fn wrap_in_overlay(
    mount: &OverlayMount,
    sandbox: PreparedProcessCommand,
) -> Result<PreparedProcessCommand, String> {
    for (path, what) in [
        (&mount.real, "the game folder"),
        (&mount.lower, "the overlay folder"),
        (&mount.upper, "the overlay folder"),
        (&mount.work, "the overlay folder"),
        (&mount.merged, "the overlay folder"),
    ] {
        absolute_and_plain(path, what)?;
    }
    let mut options = OsString::new();
    for (name, path) in [
        ("lowerdir=", &mount.lower),
        (",upperdir=", &mount.upper),
        (",workdir=", &mount.work),
    ] {
        if path.to_str().is_none() {
            return Err(format!(
                "EmuWiz's data folder path {} is not valid text, which an overlay cannot be given",
                path.display()
            ));
        }
        if let Some(why) = option_refusal(path) {
            return Err(why);
        }
        options.push(name);
        options.push(path.as_os_str());
    }
    options.push(",userxattr");
    let mut arguments: Vec<OsString> = [
        "-i",
        UNSHARE_PATH,
        "--user",
        "--map-root-user",
        "--mount",
        "--propagation",
        "private",
        "--",
        SHELL_PATH,
        "-c",
        MOUNT_SCRIPT,
        "emuwiz-dos-overlay",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    arguments.push(mount.real.clone().into());
    arguments.push(mount.lower.clone().into());
    arguments.push(options);
    arguments.push(mount.merged.clone().into());
    arguments.push(sandbox.executable.into());
    arguments.extend(sandbox.arguments);
    Ok(PreparedProcessCommand {
        executable: PathBuf::from(ENV_PATH),
        arguments,
        working_directory: sandbox.working_directory,
    })
}

/// The original folder a layer belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealFolder {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
}

impl RealFolder {
    /// `path` must be a real folder, not a link. Only `stat` is used.
    pub fn inspect(path: &Path) -> Result<Self, String> {
        let metadata = std::fs::symlink_metadata(path)
            .map_err(|error| format!("{} is unavailable: {error}", path.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(format!("{} is not a real folder", path.display()));
        }
        Ok(Self {
            path: path.to_path_buf(),
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

/// What `row.txt` says.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    row: PathBuf,
    real: RealFolder,
    config_sha256: String,
}

impl Record {
    fn render(&self) -> Result<String, String> {
        let text = |path: &Path| {
            path.to_str()
                .filter(|text| !text.contains(['\n', '\r']))
                .map(str::to_owned)
                .ok_or_else(|| {
                    format!(
                        "{} cannot be recorded (its name is not plain text)",
                        path.display()
                    )
                })
        };
        Ok(format!(
            "row={}\nreal={}\ndevice={}\ninode={}\nconfig_sha256={}\n",
            text(&self.row)?,
            text(&self.real.path)?,
            self.real.device,
            self.real.inode,
            self.config_sha256
        ))
    }

    fn parse(text: &str) -> Option<Self> {
        let field = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        };
        Some(Self {
            row: PathBuf::from(field("row")?),
            real: RealFolder {
                path: PathBuf::from(field("real")?),
                device: field("device")?.parse().ok()?,
                inode: field("inode")?.parse().ok()?,
            },
            config_sha256: field("config_sha256")?.to_owned(),
        })
    }

    fn read(folder: &Path) -> Option<Self> {
        let path = folder.join(RECORD_FILE);
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        if !metadata.is_file() || metadata.len() > 64 * 1024 {
            return None;
        }
        Self::parse(&std::fs::read_to_string(path).ok()?)
    }

    /// Whether this layer was made over `real`: the same folder by path, or
    /// the same folder moved (same device and inode).
    fn same_folder(&self, real: &RealFolder) -> bool {
        self.real.path == real.path
            || (self.real.device == real.device && self.real.inode == real.inode)
    }
}

pub(super) fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// After a removal's journal line could not be written: renames the hidden
/// `.removing` folder back to where it was (never over anything) and says
/// why nothing was removed.
pub(super) fn put_back(removing: &Path, folder: &Path, error: &str) -> String {
    match rename_noreplace(removing, folder) {
        Ok(()) => {
            format!("the removal could not be written down ({error}), so nothing was removed")
        }
        Err(back) => format!(
            "the removal could not be written down ({error}), so nothing was removed; it is \
             kept in {} because it could not be put back ({back})",
            removing.display()
        ),
    }
}

pub(super) fn journal(folder: &Path, line: &str) -> Result<(), String> {
    let path = folder.join(JOURNAL_FILE);
    let failed =
        |error: std::io::Error| format!("{} could not be written: {error}", path.display());
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(failed)?;
    writeln!(
        file,
        "{} {}",
        unix_seconds(),
        line.replace(['\n', '\r'], " ")
    )
    .map_err(failed)?;
    file.sync_all().map_err(failed)
}

/// Replaces EmuWiz's own `row.txt`: written and synced under a second name,
/// then renamed over the old record.
fn write_record(folder: &Path, rendered: &str) -> Result<(), String> {
    let staged = folder.join(format!("{RECORD_FILE}.new"));
    let failed =
        |error: std::io::Error| format!("the overlay record could not be written: {error}");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&staged)
        .map_err(failed)?;
    file.write_all(rendered.as_bytes()).map_err(failed)?;
    file.sync_all().map_err(failed)?;
    std::fs::rename(&staged, folder.join(RECORD_FILE)).map_err(failed)
}

pub(super) fn private_folder(path: &Path) -> Result<(), String> {
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(path)
                .map_err(|error| format!("{} is unavailable: {error}", path.display()))?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(format!("{} is not a real folder", path.display()));
            }
            Ok(())
        }
        Err(error) => Err(format!("{} could not be created: {error}", path.display())),
    }
}

/// Moves `from` to a new name beside it that starts with `stem`, never onto
/// anything that exists. Returns the new path.
pub(super) fn move_aside(from: &Path, stem: &str) -> Result<PathBuf, String> {
    let parent = from
        .parent()
        .ok_or_else(|| format!("{} has no parent folder", from.display()))?;
    let stamp = unix_seconds();
    for attempt in 0..100 {
        let name = if attempt == 0 {
            format!("{stem}-{stamp}")
        } else {
            format!("{stem}-{stamp}-{attempt}")
        };
        let to = parent.join(name);
        match rename_noreplace(from, &to) {
            Ok(()) => return Ok(to),
            Err(NoClobberError::DestinationExists) => {}
            Err(error) => {
                return Err(format!(
                    "{} could not be moved aside: {error}",
                    from.display()
                ));
            }
        }
    }
    Err(format!(
        "{} could not be moved aside: no free name",
        from.display()
    ))
}

/// Why something was moved aside. Recorded so a later retention rule can
/// tell the cases apart; nothing in EmuWiz deletes any of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetAsideReason {
    /// "Reset this game's changes".
    Reset,
    /// "Start again from the original" after the original was replaced.
    StartAgain,
    /// It was current when an earlier one was brought back.
    ReplacedByEarlier,
}

impl SetAsideReason {
    const ALL: [Self; 3] = [Self::Reset, Self::StartAgain, Self::ReplacedByEarlier];

    /// The word in the folder name (`<what>.<word>-<time>`) and the record.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Reset => "reset",
            Self::StartAgain => "replaced",
            Self::ReplacedByEarlier => "earlier",
        }
    }
}

/// Something a Reset, a replaced original or a brought-back earlier copy
/// moved aside. It is never deleted, and it can be brought back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAside {
    pub path: PathBuf,
    /// When it was moved aside (seconds since 1970).
    pub unix_seconds: u64,
    pub reason: SetAsideReason,
    /// The player ticked "Keep" on it. Nothing acts on this yet; it is
    /// recorded for the later retention rule (owner instruction 13).
    pub kept_by_player: bool,
}

/// `<moved-aside folder>.txt`, beside it: `reason=` and `kept_by_player=`.
fn aside_record(aside: &Path) -> PathBuf {
    let mut name = aside.file_name().unwrap_or_default().to_os_string();
    name.push(".txt");
    aside.with_file_name(name)
}

fn write_aside_record(aside: &Path, reason: SetAsideReason, kept: bool) -> Result<(), String> {
    let record = aside_record(aside);
    let staged = record.with_extension("txt.new");
    let failed =
        |error: std::io::Error| format!("{} could not be written: {error}", record.display());
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&staged)
        .map_err(failed)?;
    file.write_all(format!("reason={}\nkept_by_player={kept}\n", reason.word()).as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(failed)?;
    std::fs::rename(&staged, &record).map_err(failed)
}

/// [`move_aside`] under `<what>.<reason>`, with its record written.
pub(super) fn move_aside_for(
    from: &Path,
    what: &str,
    reason: SetAsideReason,
) -> Result<PathBuf, String> {
    let aside = move_aside(from, &format!("{what}.{}", reason.word()))?;
    write_aside_record(&aside, reason, false)?;
    Ok(aside)
}

/// The reason and time in a name [`move_aside_for`] gives for `what`.
fn set_aside_name(name: &str, what: &str) -> Option<(SetAsideReason, u64)> {
    let rest = name.strip_prefix(what)?.strip_prefix('.')?;
    let (reason, rest) = SetAsideReason::ALL
        .into_iter()
        .find_map(|reason| Some((reason, rest.strip_prefix(reason.word())?.strip_prefix('-')?)))?;
    Some((reason, rest.split('-').next()?.parse().ok()?))
}

/// The folders in `folder` that [`move_aside_for`] made for `what`, newest
/// first.
pub(super) fn set_aside_in(folder: &Path, what: &str) -> Vec<SetAside> {
    let mut found: Vec<SetAside> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let (reason, unix_seconds) = set_aside_name(&name, what)?;
            let path = entry.path();
            if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
                return None;
            }
            let kept_by_player = std::fs::read_to_string(aside_record(&path))
                .is_ok_and(|text| text.lines().any(|line| line == "kept_by_player=true"));
            Some(SetAside {
                path,
                unix_seconds,
                reason,
                kept_by_player,
            })
        })
        .collect();
    found.sort_by(|a, b| {
        b.unix_seconds
            .cmp(&a.unix_seconds)
            .then_with(|| b.path.cmp(&a.path))
    });
    found
}

/// The "Keep" tick on one moved-aside copy of `what` in `folder`.
pub(super) fn set_kept_by_player(
    folder: &Path,
    what: &str,
    aside: &Path,
    kept: bool,
) -> Result<(), String> {
    let found = set_aside_in(folder, what)
        .into_iter()
        .find(|candidate| candidate.path == aside)
        .ok_or("that earlier copy is no longer there")?;
    write_aside_record(&found.path, found.reason, kept)?;
    journal(
        folder,
        &format!("kept_by_player={kept} for {}", found.path.display()),
    )
}

fn has_entries(folder: &Path) -> bool {
    std::fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some())
}

/// One game's layer, ready to mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameOverlay {
    pub folder: PathBuf,
    pub mount: OverlayMount,
}

impl GameOverlay {
    fn at(folder: PathBuf, real: &RealFolder) -> Self {
        Self {
            mount: OverlayMount {
                real: real.path.clone(),
                lower: folder.join("lower"),
                upper: folder.join("upper"),
                work: folder.join("work"),
                merged: folder.join("merged"),
            },
            folder,
        }
    }

    /// How the changes were layered over the game at its last start (the
    /// word of `dosbox_sandbox::OverlayMechanism`), for the game's details.
    #[must_use]
    pub fn mechanism(&self) -> Option<String> {
        let path = self.folder.join(MECHANISM_FILE);
        std::fs::symlink_metadata(&path)
            .is_ok_and(|about| about.is_file() && about.len() <= 64)
            .then(|| std::fs::read_to_string(path).ok())
            .flatten()
            .map(|word| word.trim().to_owned())
    }

    /// Records how this start layers the changes. Journalled when it differs
    /// from the last start's.
    pub fn note_mechanism(&self, word: &str) -> Result<(), String> {
        if self.mechanism().as_deref() == Some(word) {
            return Ok(());
        }
        journal(&self.folder, &format!("changes are layered by: {word}"))?;
        super::game_working_copy::replace(
            &self.folder.join(MECHANISM_FILE),
            format!("{word}\n").as_bytes(),
        )
        .map_err(|error| format!("how the changes are layered could not be recorded: {error}"))
    }

    /// Whether the game has saved or changed anything yet.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        has_entries(&self.mount.upper)
    }

    /// "Reset this game's changes": moves everything the game changed aside
    /// (`upper.reset-<time>` in the same folder) and starts an empty layer.
    /// Nothing is deleted and the original is not involved. Returns where the
    /// changes went, or `None` when there were none.
    pub fn reset(&self) -> Result<Option<PathBuf>, String> {
        // A game played from EmuWiz's kept copy of its folder: the copy is
        // what holds the player's progress, and it is moved aside whole.
        let copy = self.folder.join(COPY_FOLDER);
        if std::fs::symlink_metadata(&copy).is_ok_and(|about| about.is_dir()) {
            journal(&self.folder, "reset requested: moving the kept copy aside")?;
            let kept = move_aside_for(&copy, COPY_FOLDER, SetAsideReason::Reset)?;
            journal(
                &self.folder,
                &format!("reset: the kept copy was moved to {}", kept.display()),
            )?;
            return Ok(Some(kept));
        }
        if !self.has_changes() {
            return Ok(None);
        }
        journal(&self.folder, "reset requested: moving upper aside")?;
        let kept = move_aside_for(&self.mount.upper, "upper", SetAsideReason::Reset)?;
        private_folder(&self.mount.upper)?;
        journal(
            &self.folder,
            &format!("reset: the game's changes were moved to {}", kept.display()),
        )?;
        Ok(Some(kept))
    }

    /// The changes earlier Resets moved aside, newest first.
    #[must_use]
    pub fn earlier(&self) -> Vec<SetAside> {
        let mut found = set_aside_in(&self.folder, "upper");
        found.extend(set_aside_in(&self.folder, COPY_FOLDER));
        found.sort_by(|a, b| {
            b.unix_seconds
                .cmp(&a.unix_seconds)
                .then_with(|| b.path.cmp(&a.path))
        });
        found
    }

    /// Whether `earlier` is a moved-aside kept copy of the game folder (not
    /// a moved-aside layer of changes).
    fn is_earlier_copy(&self, earlier: &Path) -> bool {
        set_aside_in(&self.folder, COPY_FOLDER)
            .iter()
            .any(|kept| kept.path == earlier)
    }

    /// The "Keep" tick on one of [`Self::earlier`].
    pub fn set_kept_by_player(&self, earlier: &Path, kept: bool) -> Result<(), String> {
        let what = if self.is_earlier_copy(earlier) {
            COPY_FOLDER
        } else {
            "upper"
        };
        set_kept_by_player(&self.folder, what, earlier, kept)
    }

    /// "Use this one again": the game's current changes are moved aside
    /// (exactly as Reset does) and the chosen earlier ones take their place.
    /// Nothing is deleted. Returns where the current changes went.
    pub fn use_again(&self, earlier: &Path) -> Result<Option<PathBuf>, String> {
        if !self.earlier().iter().any(|kept| kept.path == earlier) {
            return Err("those earlier changes are no longer there".into());
        }
        journal(
            &self.folder,
            &format!("{BRINGING_BACK}{}", earlier.display()),
        )?;
        let copy = self.folder.join(COPY_FOLDER);
        let has_copy = std::fs::symlink_metadata(&copy).is_ok();
        if self.is_earlier_copy(earlier) {
            // An earlier kept copy of the game folder takes the place of the
            // current one, which is moved aside first. So is a layer of
            // changes, should the game have one: one game, one current copy.
            let aside = if has_copy {
                Some(move_aside_for(
                    &copy,
                    COPY_FOLDER,
                    SetAsideReason::ReplacedByEarlier,
                )?)
            } else if self.has_changes() {
                let aside = move_aside_for(
                    &self.mount.upper,
                    "upper",
                    SetAsideReason::ReplacedByEarlier,
                )?;
                private_folder(&self.mount.upper)?;
                Some(aside)
            } else {
                None
            };
            rename_noreplace(earlier, &copy).map_err(|error| {
                format!("{} could not be brought back: {error}", earlier.display())
            })?;
            self.note_mechanism(super::dosbox_folder_copy::WORD)?;
            return Ok(aside);
        }
        // An earlier layer of changes for a game now played from a kept
        // copy: the copy is moved aside, so the layer is what is played.
        let copy_aside = if has_copy {
            Some(move_aside_for(
                &copy,
                COPY_FOLDER,
                SetAsideReason::ReplacedByEarlier,
            )?)
        } else {
            None
        };
        let aside = if self.has_changes() {
            Some(move_aside_for(
                &self.mount.upper,
                "upper",
                SetAsideReason::ReplacedByEarlier,
            )?)
        } else {
            // An empty layer holds nothing of the player's; `remove_dir`
            // refuses anything that is not an empty folder.
            match std::fs::remove_dir(&self.mount.upper) {
                Ok(()) => None,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(format!(
                        "{} could not be replaced: {error}",
                        self.mount.upper.display()
                    ));
                }
            }
        };
        rename_noreplace(earlier, &self.mount.upper)
            .map_err(|error| format!("{} could not be brought back: {error}", earlier.display()))?;
        journal(
            &self.folder,
            &format!(
                "brought back {}; to undo this, use again: {}",
                earlier.display(),
                aside
                    .as_deref()
                    .map_or_else(|| "(there were none)".into(), |p| p.display().to_string())
            ),
        )?;
        Ok(aside.or(copy_aside))
    }
}

/// The space the files under a folder use, as far as it could be counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counted {
    pub bytes: u64,
    /// Everything was looked at. When not, there may be more.
    pub whole: bool,
}

impl Counted {
    #[must_use]
    pub fn exact(bytes: u64) -> Self {
        Self { bytes, whole: true }
    }

    /// Whether anything can be said about the size.
    #[must_use]
    pub fn is_known(self) -> bool {
        self.whole || self.bytes > 0
    }

    /// "1.2 GB", "at least 1.2 GB", or "size not known".
    #[must_use]
    pub fn words(self) -> String {
        if self.whole {
            super::dosbox_folder_copy::size_words(self.bytes)
        } else {
            least_left(self.bytes).unwrap_or_else(|| "size not known".to_owned())
        }
    }
}

/// Counts the files under `folder` (names and sizes only).
#[must_use]
pub fn count(folder: &Path) -> Counted {
    let mut counted = Counted::exact(0);
    let mut pending = vec![folder.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            counted.whole = false;
            continue;
        };
        for entry in entries {
            match entry.and_then(|entry| Ok((entry.path(), entry.metadata()?))) {
                Ok((path, about)) if about.is_dir() => pending.push(path),
                Ok((_, about)) if about.is_file() => {
                    counted.bytes = counted.bytes.saturating_add(about.len());
                }
                Ok(_) => {}
                Err(_) => counted.whole = false,
            }
        }
    }
    counted
}

/// The bytes in the files under `folder`. A folder that cannot be read counts
/// for nothing, so there may be more: see [`count`].
#[must_use]
pub fn bytes_in(folder: &Path) -> u64 {
    count(folder).bytes
}

/// How much is left of a removal that did not end, for a sentence: a folder
/// that could not be removed often cannot be read either, so this is the
/// least it can be. `None` when nothing could be counted.
#[must_use]
pub fn least_left(bytes: u64) -> Option<String> {
    (bytes > 0).then(|| format!("at least {}", super::dosbox_folder_copy::size_words(bytes)))
}

/// See [`GameOverlay::interrupted_use_again`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterruptedUseAgain {
    /// The earlier changes the player chose; still among the earlier ones.
    pub chosen: PathBuf,
    /// What had been in use and was already moved aside.
    pub moved_aside: Vec<PathBuf>,
}

/// How a journal line of "Use this one again" starts.
const BRINGING_BACK: &str = "bringing back ";

/// In the reason of a removal that stopped after deleting began. Every other
/// refusal of a removal deleted nothing.
pub const PARTLY_REMOVED: &str = "part of it may already be gone";

/// Deletes a `.removing` folder: what is in its folders first, its own files
/// last, so that a record in it still says what it was if this is cut off.
pub(super) fn delete_removed(removing: &Path) -> Result<(), String> {
    let partly = |error: std::io::Error| partly_removed(removing, &error);
    for entry in std::fs::read_dir(removing).map_err(partly)? {
        let entry = entry.map_err(partly)?;
        if entry.file_type().map_err(partly)?.is_dir() {
            std::fs::remove_dir_all(entry.path()).map_err(partly)?;
        }
    }
    std::fs::remove_dir_all(removing).map_err(partly)
}

/// The folders called `.<name>.removing` in `folder`, where `removes` knows
/// `<name>` as one EmuWiz removes there.
pub(super) fn unfinished_removals_in(folder: &Path, removes: fn(&str) -> bool) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(removing_name)
                .is_some_and(removes)
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
        })
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

/// Deletes what is left of exactly this one of [`unfinished_removals_in`],
/// after writing it down. Returns `<name>` and the bytes freed.
pub(super) fn finish_removal_in(
    folder: &Path,
    removing: &Path,
    removes: fn(&str) -> bool,
) -> Result<(String, u64), String> {
    let name = unfinished_removals_in(folder, removes)
        .iter()
        .find(|found| *found == removing)
        .and_then(|found| removing_name(found.file_name()?.to_str()?))
        .ok_or("that unfinished removal is no longer there")?
        .to_owned();
    let bytes = bytes_in(removing);
    journal(
        folder,
        &format!("removal finished by the player: {name} ({bytes} bytes were left)"),
    )?;
    delete_removed(removing)?;
    Ok((name, bytes))
}

fn partly_removed(removing: &Path, error: &std::io::Error) -> String {
    format!(
        "{PARTLY_REMOVED} ({error}). What is left{} is in {}",
        least_left(bytes_in(removing)).map_or_else(String::new, |least| format!(" ({least})")),
        removing.display()
    )
}

/// `<name>` of a folder called `.<name>.removing`.
fn removing_name(name: &str) -> Option<&str> {
    name.strip_prefix('.')?.strip_suffix(".removing")
}

/// The running-emulator protection the kept disks use, for a DOS game's
/// folder of kept changes, and the player's own removals.
impl GameOverlay {
    /// Why nothing of this game's kept changes may be moved or removed now,
    /// or `None`: the shared process scan is asked about DOSBox, and anything
    /// but "closed" refuses (running, or cannot tell). The same scan a
    /// restore of a kept disk asks; not a second one.
    #[must_use]
    pub fn emulator_refusal(&self, observer: &dyn QuiescenceProvider) -> Option<String> {
        use super::game_working_earlier::{CANNOT_TELL, IN_USE, RUNNING};
        let binding = DirectorySaveBinding {
            game: ResolvedSaveGame::Unique(format!(
                "emuwiz-dos-changes-{}",
                self.folder
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            )),
            emulator: DOS_EMULATOR.into(),
            profile: self.folder.to_string_lossy().into_owned(),
            artifact_type: crate::save_snapshots::SaveArtifactType::SaveDirectory,
        };
        // The scan is asked under file leases, as for a kept disk: a lease
        // on the game's record and on what the game has saved (some of it,
        // for a large game) shows whether anything has those open, which is
        // what lets the scan pass over processes it may not inspect.
        let mut files = vec![self.folder.join(RECORD_FILE)];
        let mut pending = vec![self.mount.upper.clone(), self.folder.join(COPY_FOLDER)];
        while let Some(next) = pending.pop() {
            for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                    Ok(kind) if kind.is_file() && files.len() < MAX_LEASED_FILES => {
                        files.push(entry.path());
                    }
                    _ => {}
                }
            }
        }
        let patience = LeasePatience::whole_job();
        let mut leases = Vec::with_capacity(files.len());
        for file in &files {
            match CardWriteLease::acquire_within(file, None, &patience) {
                CardLeaseAttempt::Held(lease) => leases.push(lease),
                CardLeaseAttempt::Writers => return Some(IN_USE.into()),
                CardLeaseAttempt::Changed | CardLeaseAttempt::Unavailable => {
                    return Some(CANNOT_TELL.into());
                }
            }
        }
        let Some(lease) = leases.first() else {
            return Some(CANNOT_TELL.into());
        };
        let answer = observer.observe_under_card_lease(&binding, lease);
        if answer == EmulatorQuiescence::Closed && !leases.iter().all(CardWriteLease::intact) {
            return Some(IN_USE.into());
        }
        match answer {
            EmulatorQuiescence::Closed => None,
            EmulatorQuiescence::Running => Some(RUNNING.into()),
            EmulatorQuiescence::CardInUse => Some(IN_USE.into()),
            EmulatorQuiescence::Unknown => Some(CANNOT_TELL.into()),
        }
    }

    /// [`Self::reset`], refused unless DOSBox is known to be closed.
    pub fn reset_when_closed(
        &self,
        observer: &dyn QuiescenceProvider,
    ) -> Result<Option<PathBuf>, String> {
        match self.emulator_refusal(observer) {
            Some(reason) => Err(reason),
            None => self.reset(),
        }
    }

    /// [`Self::use_again`], refused unless DOSBox is known to be closed.
    pub fn use_again_when_closed(
        &self,
        earlier: &Path,
        observer: &dyn QuiescenceProvider,
    ) -> Result<Option<PathBuf>, String> {
        match self.emulator_refusal(observer) {
            Some(reason) => Err(reason),
            None => self.use_again(earlier),
        }
    }

    /// Unfinished copies of the game folder left by a copy that was
    /// interrupted (EmuWiz closed or crashed while copying). They hold no
    /// progress and are never played. One whose copy is running is not listed.
    #[must_use]
    pub fn unfinished_copies(&self) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> =
            std::fs::read_dir(&self.folder)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| {
                    entry.file_name().to_str().is_some_and(|name| {
                        name.starts_with(super::dosbox_folder_copy::PARTIAL_PREFIX)
                    }) && entry.file_type().is_ok_and(|kind| kind.is_dir())
                })
                .map(|entry| entry.path())
                .filter(|path| !super::dosbox_folder_copy::copy_is_running(path))
                .collect();
        found.sort();
        found
    }

    fn remove_folder(&self, folder: &Path, what: &str) -> Result<u64, String> {
        let name = folder
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|_| folder.parent() == Some(self.folder.as_path()))
            .ok_or("that is not something EmuWiz keeps for this game")?;
        let bytes = bytes_in(folder);
        let removing = self.folder.join(format!(".{name}.removing"));
        rename_noreplace(folder, &removing)
            .map_err(|error| format!("it could not be removed: {error}. Nothing was changed"))?;
        // Nothing is deleted unless the removal was written down first: if
        // the journal line cannot be written, the folder is put back.
        if let Err(error) = journal(
            &self.folder,
            &format!("removed by the player: {what} {name} ({bytes} bytes)"),
        ) {
            return Err(put_back(&removing, folder, &error));
        }
        delete_removed(&removing)?;
        // The small note beside a moved-aside copy goes with it.
        let _ = std::fs::remove_file(aside_record(folder));
        Ok(bytes)
    }

    /// Removals the player confirmed that did not end (EmuWiz closed, or
    /// something could not be deleted): `.<name>.removing` in this game's own
    /// folder, and only where `<name>` is one [`Self::remove_folder`] is ever
    /// given. Listed so the space is not lost out of sight; nothing is
    /// deleted before the player asks for it.
    #[must_use]
    pub fn unfinished_removals(&self) -> Vec<PathBuf> {
        unfinished_removals_in(&self.folder, Self::removes)
    }

    /// Whether [`Self::remove_folder`] is ever given something of this name.
    fn removes(name: &str) -> bool {
        name.starts_with(super::dosbox_folder_copy::PARTIAL_PREFIX)
            || set_aside_name(name, "upper").is_some()
            || set_aside_name(name, COPY_FOLDER).is_some()
    }

    /// Deletes what is left of exactly this one of
    /// [`Self::unfinished_removals`], after the player confirmed it. Written
    /// down first. Returns the bytes freed.
    pub fn finish_removal(&self, removing: &Path) -> Result<u64, String> {
        let (name, bytes) = finish_removal_in(&self.folder, removing, Self::removes)?;
        let _ = std::fs::remove_file(aside_record(&self.folder.join(name)));
        Ok(bytes)
    }

    /// A "Use this one again" that was stopped between moving the current
    /// changes aside and putting the chosen ones in their place: nothing is
    /// in use now, and both sets are still there. `None` when the game has
    /// changes in use, or a Reset or a later "Use again" came after it.
    #[must_use]
    pub fn interrupted_use_again(&self) -> Option<InterruptedUseAgain> {
        if self.has_changes() || std::fs::symlink_metadata(self.folder.join(COPY_FOLDER)).is_ok() {
            return None;
        }
        let journal = std::fs::read(self.folder.join(JOURNAL_FILE)).ok()?;
        let journal = String::from_utf8_lossy(&journal);
        let (started, chosen) = journal.lines().rev().find_map(|line| {
            let (time, what) = line.split_once(' ')?;
            if let Some(chosen) = what.strip_prefix(BRINGING_BACK) {
                return Some(Some((time.parse::<u64>().ok()?, chosen)));
            }
            (what.starts_with("brought back ") || what.starts_with("reset")).then_some(None)
        })??;
        // By name: the game's folder may have been brought over to another
        // library path since.
        let chosen = Path::new(chosen).file_name()?;
        let earlier = self.earlier();
        let chosen = earlier
            .iter()
            .find(|kept| kept.path.file_name() == Some(chosen))?
            .path
            .clone();
        let moved_aside = earlier
            .into_iter()
            .filter(|kept| {
                kept.reason == SetAsideReason::ReplacedByEarlier
                    && kept.unix_seconds >= started
                    && kept.path != chosen
            })
            .map(|kept| kept.path)
            .collect();
        Some(InterruptedUseAgain {
            chosen,
            moved_aside,
        })
    }

    /// "Remove unfinished copy": the player's own, confirmed removal of one
    /// of [`Self::unfinished_copies`]. Never one whose copy is running.
    /// Returns the bytes freed.
    pub fn remove_unfinished(&self, partial: &Path) -> Result<u64, String> {
        if !self
            .unfinished_copies()
            .iter()
            .any(|found| found == partial)
        {
            return Err(
                "that unfinished copy is no longer there, or its copy is still running".into(),
            );
        }
        self.remove_folder(partial, "unfinished copy")
    }

    /// "Remove earlier saved disk": the player's own, confirmed, permanent
    /// removal of one of [`Self::earlier`]. Refused for one with the Keep
    /// mark and unless DOSBox is known to be closed. Renamed to a hidden
    /// `.removing` sibling, then deleted; one journal line; no Undo. Returns
    /// the bytes freed.
    pub fn remove_earlier(
        &self,
        earlier: &Path,
        observer: &dyn QuiescenceProvider,
    ) -> Result<u64, String> {
        let found = self
            .earlier()
            .into_iter()
            .find(|kept| kept.path == earlier)
            .ok_or("those earlier changes are no longer there")?;
        if found.kept_by_player {
            return Err(
                "You marked this earlier saved disk to keep. Untick Keep first if you want to \
                 remove it"
                    .into(),
            );
        }
        if let Some(reason) = self.emulator_refusal(observer) {
            return Err(reason);
        }
        self.remove_folder(earlier, "earlier saved disk")
    }
}

/// The emulator label the shared process scan is asked about.
pub const DOS_EMULATOR: &str = "DOSBox";

/// Most files of a game's kept changes a lease is taken on for that check.
const MAX_LEASED_FILES: usize = 512;

/// Where the layers are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayStore {
    root: PathBuf,
}

impl OverlayStore {
    /// `<EmuWiz data folder>/dos-overlays`.
    pub fn in_data_dir() -> Result<Self, String> {
        let data = crate::app_dirs::data_dir()
            .map_err(|error| format!("EmuWiz's data folder is unknown: {error}"))?;
        Ok(Self::at(data.join(STORE_FOLDER)))
    }

    #[must_use]
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn key(row: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        let digest = Sha256::digest(row.as_os_str().as_bytes());
        digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
    }

    /// Every layer folder with a readable record.
    fn recorded(&self) -> Vec<(PathBuf, Record)> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut found: Vec<_> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| Some((entry.path(), Record::read(&entry.path())?)))
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        found
    }

    /// The layer that already belongs to this game, wherever it is kept:
    /// under the library path's own key when that one matches, otherwise the
    /// one made over the same real folder (the same path first, then the most
    /// recently used).
    fn belonging(&self, row: &Path, real: &RealFolder, config_sha256: &str) -> Option<PathBuf> {
        let own = self.root.join(Self::key(row));
        if let Some(record) = Record::read(&own)
            && (record.same_folder(real)
                || (record.row == row && record.config_sha256 == config_sha256))
        {
            return Some(own);
        }
        let used = |folder: &Path| {
            std::fs::metadata(folder.join("upper"))
                .and_then(|metadata| metadata.modified())
                .ok()
        };
        self.recorded()
            .into_iter()
            .filter(|(folder, record)| *folder != own && record.same_folder(real))
            .max_by_key(|(folder, record)| (record.real.path == real.path, used(folder)))
            .map(|(folder, _)| folder)
    }

    /// Read-only: the game's layer when it has one. Nothing is created,
    /// renamed or written.
    #[must_use]
    pub fn existing(
        &self,
        row: &Path,
        real: &RealFolder,
        config_sha256: &str,
    ) -> Option<GameOverlay> {
        self.belonging(row, real, config_sha256)
            .map(|folder| GameOverlay::at(folder, real))
    }

    /// The game's layer, made ready to mount. A layer that belongs to this
    /// game under another library path is brought over (renamed, journalled);
    /// one at this library path that belongs to a different game is set aside
    /// (renamed, journalled). Nothing is ever deleted, and a second empty
    /// layer is never made beside one that matches.
    pub fn open(
        &self,
        row: &Path,
        real: &RealFolder,
        config_sha256: &str,
    ) -> Result<GameOverlay, String> {
        absolute_and_plain(row, "the library path")?;
        absolute_and_plain(&real.path, "the game folder")?;
        if let Some(parent) = self.root.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("{} could not be created: {error}", parent.display()))?;
        }
        private_folder(&self.root)?;
        let own = self.root.join(Self::key(row));
        let record = Record {
            row: row.to_path_buf(),
            real: real.clone(),
            config_sha256: config_sha256.to_owned(),
        };
        let rendered = record.render()?;
        let belonging = self.belonging(row, real, config_sha256);
        if belonging.as_ref() != Some(&own) && std::fs::symlink_metadata(&own).is_ok() {
            // Something else is kept under this library path: another game's
            // progress (or an unfinished folder). It stays, under a new name.
            journal(
                &own,
                &format!(
                    "set aside: {} now leads to {}, which is not the game this belongs to",
                    row.display(),
                    real.path.display()
                ),
            )?;
            let name = own
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("overlay");
            move_aside(&own, &format!("{name}.set-aside"))?;
        }
        match &belonging {
            Some(folder) if *folder == own => {}
            Some(folder) => {
                journal(
                    folder,
                    &format!(
                        "adopted: the same game folder {} is now at library path {}",
                        real.path.display(),
                        row.display()
                    ),
                )?;
                rename_noreplace(folder, &own).map_err(|error| {
                    format!(
                        "this game's kept changes at {} could not be brought over: {error}",
                        folder.display()
                    )
                })?;
            }
            None => {
                private_folder(&own)?;
                journal(
                    &own,
                    &format!("created for {} over {}", row.display(), real.path.display()),
                )?;
            }
        }
        let overlay = GameOverlay::at(own, real);
        for folder in [
            &overlay.mount.upper,
            &overlay.mount.work,
            &overlay.mount.lower,
            &overlay.mount.merged,
        ] {
            private_folder(folder)?;
        }
        if Record::read(&overlay.folder).as_ref() != Some(&record) {
            write_record(&overlay.folder, &rendered)?;
        }
        Ok(overlay)
    }

    /// Empty folders for one probe mount over `real`, inside the store so the
    /// probe meets the same filesystem the game's layer would.
    pub fn probe_folders(&self, real: &Path) -> Result<ProbeFolders, String> {
        if let Some(parent) = self.root.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("{} could not be created: {error}", parent.display()))?;
        }
        private_folder(&self.root)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.subsec_nanos());
        let folder = self.root.join(format!(
            "probe-{}-{}-{nanos}",
            std::process::id(),
            unix_seconds()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .map_err(|error| format!("{} could not be created: {error}", folder.display()))?;
        let probe = ProbeFolders {
            mount: OverlayMount {
                real: real.to_path_buf(),
                lower: folder.join("lower"),
                upper: folder.join("upper"),
                work: folder.join("work"),
                merged: folder.join("merged"),
            },
            folder,
        };
        for folder in [
            &probe.mount.upper,
            &probe.mount.work,
            &probe.mount.lower,
            &probe.mount.merged,
        ] {
            private_folder(folder)?;
        }
        Ok(probe)
    }
}

/// The throw-away folders of one probe. Dropping removes exactly the empty
/// folders this made (never recursively, never anything with content).
#[derive(Debug)]
pub struct ProbeFolders {
    folder: PathBuf,
    pub mount: OverlayMount,
}

impl Drop for ProbeFolders {
    fn drop(&mut self) {
        // The kernel leaves an empty `work/work` behind.
        let _ = std::fs::remove_dir(self.mount.work.join("work"));
        for folder in [
            &self.mount.work,
            &self.mount.upper,
            &self.mount.lower,
            &self.mount.merged,
            &self.folder,
        ] {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// Why the layer's own content stops this start, or `None`.
///
/// The folder review and the player's approval are about the original
/// folder's `dosbox.conf` and start program. DOSBox is shown the merged view,
/// so if the game's kept changes hold their own copy of either file (or took
/// one away), what would start is not what was reviewed. DOS names ignore
/// case, so names are compared that way.
#[must_use]
pub fn changes_replace_reviewed_file(
    overlay: &GameOverlay,
    reviewed_files: &[&Path],
) -> Option<String> {
    for file in reviewed_files {
        let Ok(relative) = file.strip_prefix(&overlay.mount.real) else {
            return Some(format!("{} is not inside the game folder", file.display()));
        };
        let names: Vec<_> = relative.components().collect();
        let mut folders = vec![overlay.mount.upper.clone()];
        for (index, name) in names.iter().enumerate() {
            let Component::Normal(name) = name else {
                return Some(format!("{} is not a plain path", file.display()));
            };
            let wanted = name.to_string_lossy().to_lowercase();
            let last = index + 1 == names.len();
            let mut below = Vec::new();
            for folder in &folders {
                let Ok(entries) = std::fs::read_dir(folder) else {
                    continue;
                };
                for entry in entries.flatten() {
                    if entry.file_name().to_string_lossy().to_lowercase() != wanted {
                        continue;
                    }
                    let plain_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                    if last || !plain_folder {
                        return Some(format!(
                            "this game's kept changes replace {} (kept as {}), so what would \
                             start is not what was reviewed. Use \"Reset this game's changes\" \
                             to set them aside, then check again",
                            file.display(),
                            entry.path().display()
                        ));
                    }
                    below.push(entry.path());
                }
            }
            folders = below;
            if folders.is_empty() {
                break;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests;
