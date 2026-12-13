//! OS-level sandbox for launching DOSBox on an untrusted DOS game folder.
//!
//! Reviewing a game's `dosbox.conf` ([`crate::launch::dosbox_autoexec`]) is not
//! a security boundary: once DOSBox runs, the game and any batch file it runs
//! can issue DOSBox's own `MOUNT`, `IMGMOUNT` and `CONFIG` commands. The
//! boundary is the operating system. DOSBox only ever runs inside
//! [bubblewrap](https://github.com/containers/bubblewrap), which is
//! default-deny for the host filesystem.
//!
//! # What the sandboxed process can see
//!
//! - `/usr` read-only (the emulator, its libraries and its data), and the usual
//!   `/lib`, `/lib64`, `/bin` and `/sbin` links into it;
//! - the loader cache `/etc/ld.so.cache`, read-only;
//! - a private `/proc`, a minimal `/dev`, and a private 64 MiB `/tmp` that
//!   holds a throw-away `HOME`;
//! - the game folder, writable, at its real path. This is the only writable
//!   host path and is how saves work. It is not size-bounded, and a game can
//!   change any file in its own folder, including its next start batch;
//! - only the display, audio and authority sockets or files named in
//!   [`DosBoxHostAccess`], read-only;
//! - the DOSBox executable itself, read-only, when it is outside `/usr`. It must
//!   be a regular file reached without any symbolic link (neither the file nor a
//!   parent folder); links are refused, with the real file named, not resolved.
//!
//! Everything else is absent: the user's home, other games, saves, databases,
//! `/etc`, `/var`, `/mnt`, other users' files. A `MOUNT`, a batch file, a
//! symlink or a CUE sheet that names such a path finds nothing there.
//!
//! The sandbox also unshares the user, IPC, PID, UTS, cgroup and network
//! namespaces, starts a new session (no terminal injection), forbids nested
//! user namespaces, clears the environment (including bubblewrap's own, which would otherwise be
//! readable at `/proc/1/environ`), and runs only `-conf <config>`.
//! Every inherited descriptor above stderr is closed on exec.
//!
//! # A linked game folder
//!
//! A game whose folder is linked into the library is an original EmuWiz never
//! changes, so that folder is never bound writable. The one writable bind is
//! then a merged view ([`crate::launch::dosbox_overlay`]): the real folder
//! underneath, read-only, and the game's own folder of changes under EmuWiz's
//! data folder on top, at the same path the game folder has.
//!
//! bubblewrap 0.9 cannot make that view itself, so there is exactly one step
//! before it, and it is the only place a shell is involved:
//!
//! `/usr/bin/env -i /usr/bin/unshare --user --map-root-user --mount
//! --propagation private -- /usr/bin/sh -c <script> emuwiz-dos-overlay <real>
//! <lower> <options> <merged> /usr/bin/bwrap <the sandbox above>`
//!
//! - every program is named by a fixed absolute path, never found on `PATH`,
//!   and `env -i` gives the step an empty environment;
//! - `<script>` is the compile-time constant
//!   [`crate::launch::dosbox_overlay::MOUNT_SCRIPT`]: `set -eu`, bind the real
//!   folder onto an empty folder, make that bind read-only, mount the overlay,
//!   `exec` the sandbox. No path or name is ever written into the script; the
//!   folders are positional parameters, used only quoted. The game folder's
//!   own path is never part of the overlay's option string;
//! - the step runs as the only user of a private user and mount namespace, so
//!   its mounts exist for this DOSBox session alone and vanish with it;
//! - if any step fails, the shell exits non-zero there and bubblewrap is
//!   never started. There is no fall-back to binding the real folder;
//! - inside that namespace bubblewrap builds the same sandbox as above (with
//!   `--uid`/`--gid` so DOSBox still runs as the player, not as root) and
//!   binds the merged view where the game folder is.
//!
//! Before any linked game is offered or started the whole chain is run once
//! with `true` over throw-away folders beside the game's own
//! ([`probe_overlay_sandbox`]). Where the kernel refuses (no unprivileged
//! overlay, a data folder that cannot hold an overlay's upper layer, a game
//! folder on a filesystem the kernel will not take as the lower layer) the
//! game is refused with that reason. Nothing is copied instead.
//!
//! # Fail closed
//!
//! There is no unsandboxed path. `bwrap` is looked up only at a fixed absolute
//! path, a probe must succeed before anything is spawned, and if `bwrap`
//! cannot set the sandbox up at launch it exits without starting DOSBox.
//!
//! On Ubuntu 24.04 and later, AppArmor denies unprivileged user namespaces by
//! default (`kernel.apparmor_restrict_unprivileged_userns=1`), so the probe
//! fails and DOSBox is refused. The refusal names the cause and points to
//! `docs/DOSBOX_SANDBOX_UBUNTU.md` (Ubuntu's own `bwrap-userns-restrict`
//! profile). EmuWiz never changes that setting or installs a profile itself.
//!
//! # What this does not provide
//!
//! - **Approval is not security.** The user approving a start command is a
//!   trust decision about the game; the sandbox is what limits the damage.
//! - **X11 is weak.** Any process on the user's X server can read keystrokes
//!   and screen contents of the other clients. Prefer Wayland.
//! - **The game folder is fully exposed to the game**, read and write.
//! - **Audio is off by default.** A PulseAudio client can usually load sound
//!   server modules (some write to arbitrary files) and record the microphone,
//!   so [`DosBoxHostAccess::with_sound_server`] is an explicit weakening.
//! - No seccomp filter is applied, so the whole syscall surface of the kernel
//!   is reachable. `/proc` still reveals the game's path, mount table and host
//!   device names inside the sandbox.
//! - DOSBox and the kernel can have vulnerabilities; this is a boundary, not a
//!   proof.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::launch::dosbox_command::DosBoxCommand;
use crate::launch::dosbox_overlay::{OverlayMount, wrap_in_overlay};
use crate::launch::process_spawn::PreparedProcessCommand;

/// The only place `bwrap` is looked for. Never searched on `PATH`.
pub const BWRAP_PATH: &str = "/usr/bin/bwrap";

/// Size cap of the private `/tmp`.
pub const SANDBOX_TMP_BYTES: u64 = 64 * 1024 * 1024;

/// The explicit, read-only host grants a launch adds on top of the default
/// sandbox, and the only environment DOSBox receives besides `PATH` and `HOME`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DosBoxHostAccess {
    /// Absolute files or sockets bound read-only at their own path, such as a
    /// Wayland socket, an X11 socket, an `XAUTHORITY` file or a sound socket.
    pub read_only_paths: Vec<PathBuf>,
    /// Environment variables DOSBox may see (`DISPLAY`, `WAYLAND_DISPLAY`...).
    pub environment: Vec<(String, String)>,
}

impl DosBoxHostAccess {
    /// No display, no audio, no extra environment.
    pub fn none() -> Self {
        Self::default()
    }

    /// Grants the current desktop session's display and audio, and nothing
    /// else: the Wayland or X11 socket, the X authority file, the PulseAudio
    /// and the variables that name them. Audio is NOT included; see
    /// [`Self::with_sound_server`].
    pub fn from_session_environment() -> Self {
        let mut access = Self::default();
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute() && dir.is_dir());
        let is_socket = |path: &Path| {
            use std::os::unix::fs::FileTypeExt;
            std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
        };
        let plain_name = |name: &str| {
            !name.is_empty() && !name.contains('/') && !name.contains('\0') && name != ".."
        };
        if let (Some(dir), Ok(name)) = (&runtime_dir, std::env::var("WAYLAND_DISPLAY"))
            && plain_name(&name)
            && is_socket(&dir.join(&name))
        {
            access.read_only_paths.push(dir.join(&name));
            access
                .environment
                .push(("XDG_RUNTIME_DIR".into(), dir.display().to_string()));
            access.environment.push(("WAYLAND_DISPLAY".into(), name));
        }
        if let Ok(display) = std::env::var("DISPLAY")
            && let Some(number) = display
                .strip_prefix(':')
                .map(|rest| rest.split('.').next().unwrap_or(""))
                .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        {
            let socket = PathBuf::from(format!("/tmp/.X11-unix/X{number}"));
            if is_socket(&socket) {
                access.read_only_paths.push(socket);
                access.environment.push(("DISPLAY".into(), display.clone()));
                if let Some(authority) = std::env::var_os("XAUTHORITY").map(PathBuf::from)
                    && authority.is_absolute()
                    && std::fs::symlink_metadata(&authority).is_ok_and(|m| m.is_file())
                {
                    access.read_only_paths.push(authority.clone());
                    access
                        .environment
                        .push(("XAUTHORITY".into(), authority.display().to_string()));
                }
            }
        }
        access
    }

    /// Opt-in: also grants the user's PulseAudio-compatible socket. This is a
    /// deliberate weakening. A client of that socket can normally load sound
    /// server modules, and some of those write to arbitrary files, and it can
    /// record from the microphone. Without it DOSBox runs silent.
    pub fn with_sound_server(mut self) -> Self {
        let pulse = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("pulse").join("native"));
        if let Some(pulse) = pulse {
            use std::os::unix::fs::FileTypeExt;
            if std::fs::symlink_metadata(&pulse).is_ok_and(|m| m.file_type().is_socket()) {
                self.environment
                    .push(("PULSE_SERVER".into(), format!("unix:{}", pulse.display())));
                self.read_only_paths.push(pulse);
            }
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DosBoxSandboxError {
    /// `bwrap` is missing, or it could not create the sandbox here (for
    /// example unprivileged user namespaces are disabled).
    Unavailable(String),
    /// A path or grant was refused before anything was built.
    InvalidGrant(String),
}

impl DosBoxSandboxError {
    pub fn detail(&self) -> &str {
        match self {
            Self::Unavailable(detail) | Self::InvalidGrant(detail) => detail,
        }
    }
}

fn clean_absolute(path: &Path, what: &str) -> Result<(), DosBoxSandboxError> {
    let bad = |why: &str| Err(DosBoxSandboxError::InvalidGrant(format!("{what}: {why}")));
    if !path.is_absolute() {
        return bad("the path is not absolute");
    }
    if path.to_string_lossy().contains('\0') {
        return bad("the path contains a NUL");
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return bad("the path contains `.` or `..`");
    }
    Ok(())
}

/// Arguments shared by the real launch and the availability probe.
pub(crate) fn base_arguments() -> Vec<OsString> {
    fn add(args: &mut Vec<OsString>, items: &[&str]) {
        args.extend(items.iter().map(OsString::from));
    }
    let mut args: Vec<OsString> = Vec::new();
    add(
        &mut args,
        &[
            "--unshare-user",
            "--unshare-ipc",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-uts",
            "--unshare-cgroup",
            "--disable-userns",
            "--new-session",
            "--clearenv",
        ],
    );
    add(&mut args, &["--ro-bind", "/usr", "/usr"]);
    add(&mut args, &["--symlink", "usr/lib", "/lib"]);
    add(&mut args, &["--symlink", "usr/lib64", "/lib64"]);
    add(&mut args, &["--symlink", "usr/bin", "/bin"]);
    add(&mut args, &["--symlink", "usr/sbin", "/sbin"]);
    add(
        &mut args,
        &["--ro-bind-try", "/etc/ld.so.cache", "/etc/ld.so.cache"],
    );
    add(&mut args, &["--proc", "/proc", "--dev", "/dev"]);
    args.push("--size".into());
    args.push(SANDBOX_TMP_BYTES.to_string().into());
    add(&mut args, &["--tmpfs", "/tmp", "--dir", "/tmp/home"]);
    add(&mut args, &["--setenv", "PATH", "/usr/bin:/bin"]);
    add(&mut args, &["--setenv", "HOME", "/tmp/home"]);
    args
}

/// Proves that `bwrap` exists at `bwrap` and can build the sandbox on this
/// machine, by running `true` inside it. Nothing from the game is touched.
pub fn probe_sandbox(bwrap: &Path) -> Result<(), DosBoxSandboxError> {
    let unavailable =
        |why: String| DosBoxSandboxError::Unavailable(format!("{}: {why}", bwrap.display()));
    let metadata = std::fs::symlink_metadata(bwrap)
        .map_err(|error| unavailable(format!("bubblewrap is not installed ({error})")))?;
    if !metadata.is_file() {
        return Err(unavailable("it is not a regular file".into()));
    }
    let mut arguments = base_arguments();
    arguments.push("--".into());
    arguments.push("/usr/bin/true".into());
    let output = Command::new(bwrap)
        .args(&arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| unavailable(error.to_string()))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(unavailable(format!(
        "the sandbox could not be created ({}): {}. {}",
        output.status,
        stderr.trim().chars().take(300).collect::<String>(),
        sandbox_denial_hint(apparmor_restricts_userns())
    )))
}

const APPARMOR_USERNS_SYSCTL: &str = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";

/// `Some(true)` when AppArmor restricts unprivileged user namespaces here,
/// `None` when the kernel has no such setting or it cannot be read.
fn apparmor_restricts_userns() -> Option<bool> {
    let value = std::fs::read_to_string(APPARMOR_USERNS_SYSCTL).ok()?;
    Some(value.trim() == "1")
}

/// What the user can do about a sandbox that could not be created. DOSBox is
/// refused either way; this only explains why.
pub(crate) fn sandbox_denial_hint(apparmor_restricted: Option<bool>) -> &'static str {
    if apparmor_restricted == Some(true) {
        "AppArmor restricts unprivileged user namespaces on this system \
         (kernel.apparmor_restrict_unprivileged_userns=1), which stops bubblewrap. \
         Ubuntu's bwrap-userns-restrict AppArmor profile (package apparmor-profiles) \
         allows it; read docs/DOSBOX_SANDBOX_UBUNTU.md before enabling it, and do not \
         turn the restriction off. EmuWiz never runs DOSBox without the sandbox"
    } else {
        "Unprivileged user namespaces may be disabled on this system; see \
         docs/DOSBOX_SANDBOX_UBUNTU.md. EmuWiz never runs DOSBox without the sandbox"
    }
}

/// Why the emulator path cannot be used, or `None` when it is a regular file
/// reached without any symbolic link. Links are refused rather than resolved:
/// the checks below and bubblewrap's exec both use the path as given, so a
/// link (in the last component or a parent folder) could point the emulator
/// into the game's writable folder or be swapped between check and launch.
/// The message names the real file to choose instead.
fn executable_refusal(executable: &Path) -> Option<String> {
    let shown = executable.display();
    let metadata = match std::fs::symlink_metadata(executable) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some(format!("the DOSBox executable {shown} is missing"));
        }
        Err(error) => {
            return Some(format!(
                "the DOSBox executable {shown} could not be inspected ({})",
                error.kind()
            ));
        }
    };
    let real = std::fs::canonicalize(executable);
    if metadata.file_type().is_symlink() {
        return Some(match real {
            Err(_) => {
                format!("the DOSBox executable {shown} is a symbolic link whose target is missing")
            }
            Ok(real) if is_snap_launcher(executable, &real) => format!(
                "the DOSBox executable {shown} is a Snap launcher, which cannot run inside \
                 EmuWiz's sandbox; install DOSBox from your distribution's packages or as a \
                 regular file and choose that"
            ),
            Ok(real) => format!(
                "the DOSBox executable {shown} is a symbolic link; choose the real file {} instead",
                real.display()
            ),
        });
    }
    if !metadata.is_file() {
        return Some(format!(
            "the DOSBox executable {shown} is not a regular file"
        ));
    }
    match real {
        Ok(real) if real == executable => None,
        Ok(real) => Some(format!(
            "the DOSBox executable {shown} is reached through a symbolic link folder; choose \
             the real file {} instead",
            real.display()
        )),
        Err(_) => Some(format!(
            "the DOSBox executable {shown} could not be resolved"
        )),
    }
}

fn in_system_location(path: &Path) -> bool {
    matches!(path.components().nth(1), Some(Component::Normal(first)) if [
        "usr", "etc", "var", "opt", "proc", "sys", "dev", "boot", "bin", "sbin", "lib",
        "lib32", "lib64", "run", "root",
    ]
    .iter()
    .any(|system| std::ffi::OsStr::new(system) == first))
}

/// The game-folder rules applied to the real (link-free) paths. A game folder
/// that does not exist yet has nothing to resolve; bubblewrap refuses to bind
/// it. A system location is allowed only inside the real home folder, so a
/// linked home (Fedora Atomic: `/home` -> `/var/home`) keeps working.
pub(crate) fn resolved_game_refusal(
    game: &Path,
    executable: &Path,
    home: Option<&Path>,
) -> Option<String> {
    let real_game = match std::fs::canonicalize(game) {
        Ok(real) => real,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            return Some(format!(
                "the game folder {} could not be resolved ({})",
                game.display(),
                error.kind()
            ));
        }
    };
    let shown = |why: &str| {
        Some(format!(
            "the game folder {} is really {}, which {why}",
            game.display(),
            real_game.display()
        ))
    };
    let real_home = home.and_then(|home| std::fs::canonicalize(home).ok());
    if real_game.components().count() < 3 {
        return shown("is too broad to expose");
    }
    if let Some(real_home) = &real_home
        && real_home.starts_with(&real_game)
    {
        return shown("contains the home folder");
    }
    let inside_home = real_home
        .as_ref()
        .is_some_and(|real_home| real_game.starts_with(real_home));
    if in_system_location(&real_game) && !inside_home {
        return shown("is inside a system location");
    }
    // The executable is already link-free (see executable_refusal).
    if executable.starts_with(&real_game) {
        return shown("contains the DOSBox executable");
    }
    None
}

/// Snap's per-app launchers are links to `/usr/bin/snap`, which picks the app
/// from the name it was started as and needs snapd: they cannot run sandboxed.
fn is_snap_launcher(link: &Path, real: &Path) -> bool {
    link.starts_with("/snap")
        || real.starts_with("/snap")
        || real.file_name() == Some("snap".as_ref())
}

/// Builds the exact argv that runs `command` inside the sandbox. Pure: nothing
/// is probed or spawned; only metadata is read. Every part is a separate argument; there is no shell.
pub fn sandboxed_command(
    command: &DosBoxCommand,
    access: &DosBoxHostAccess,
    bwrap: &Path,
) -> Result<PreparedProcessCommand, DosBoxSandboxError> {
    sandboxed_command_over(command, access, bwrap, None)
}

/// [`sandboxed_command`] for a linked game: the same sandbox, with the merged
/// view of `overlay` as the one writable bind instead of the real folder, and
/// the mount step in front (see "A linked game folder" above). The real
/// folder is never bound writable.
pub fn sandboxed_overlay_command(
    command: &DosBoxCommand,
    access: &DosBoxHostAccess,
    bwrap: &Path,
    overlay: &OverlayMount,
) -> Result<PreparedProcessCommand, DosBoxSandboxError> {
    sandboxed_command_over(
        command,
        access,
        bwrap,
        Some((overlay, OverlayMechanism::Unshare)),
    )
}

/// How a linked game's layer of changes is put over its folder. Chosen for
/// each start by trying it ([`choose_overlay_mechanism`]), never from the
/// name or version of the system or of bubblewrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayMechanism {
    /// Bubblewrap mounts the overlay itself (`--overlay-src`, `--overlay`).
    /// Needs no other program and works where only bubblewrap may make a
    /// user namespace.
    Bubblewrap,
    /// The mount step in front of bubblewrap
    /// ([`crate::launch::dosbox_overlay::wrap_in_overlay`]): needs
    /// unrestricted unprivileged user namespaces.
    Unshare,
    /// No layer: EmuWiz's kept copy of the game folder
    /// ([`crate::launch::dosbox_folder_copy`]) is the one writable bind, at
    /// the game folder's path. Never chosen by probing: it is used for a
    /// game that has such a copy. The mount's `merged` is the copy.
    FolderCopy,
}

impl OverlayMechanism {
    /// The word recorded with the game's kept changes and shown in details.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Bubblewrap => "bubblewrap-overlay",
            Self::Unshare => "unshare-overlay",
            Self::FolderCopy => crate::launch::dosbox_folder_copy::WORD,
        }
    }
}

/// [`sandboxed_overlay_command`] by the chosen mechanism. Both use the same
/// kept layer (`upper` and `work`), so a game's changes are the same
/// whichever one a start uses. The real folder is only ever the read-only
/// lower layer.
pub fn sandboxed_overlay_command_by(
    command: &DosBoxCommand,
    access: &DosBoxHostAccess,
    bwrap: &Path,
    overlay: &OverlayMount,
    mechanism: OverlayMechanism,
) -> Result<PreparedProcessCommand, DosBoxSandboxError> {
    sandboxed_command_over(command, access, bwrap, Some((overlay, mechanism)))
}

/// Bubblewrap's own overlay: `real` read-only below, `upper` writable above,
/// shown at `destination`.
fn bwrap_overlay_arguments(overlay: &OverlayMount, destination: &Path) -> Vec<OsString> {
    vec![
        "--overlay-src".into(),
        overlay.real.clone().into(),
        "--overlay".into(),
        overlay.upper.clone().into(),
        overlay.work.clone().into(),
        destination.into(),
    ]
}

/// Runs bubblewrap once with `true` and its own overlay over the throw-away
/// folders in `overlay`. Proves that the installed bubblewrap knows the
/// option and that this kernel lets it mount the overlay here. Nothing of
/// the game is changed.
pub fn probe_bwrap_overlay(bwrap: &Path, overlay: &OverlayMount) -> Result<(), DosBoxSandboxError> {
    let unavailable = |why: String| DosBoxSandboxError::Unavailable(why);
    let mut arguments = base_arguments();
    arguments.extend(bwrap_overlay_arguments(overlay, &overlay.real));
    arguments.push("--".into());
    arguments.push("/usr/bin/true".into());
    let output = Command::new(bwrap)
        .args(&arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| unavailable(format!("{}: {error}", bwrap.display())))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(unavailable(format!(
        "bubblewrap could not put its own overlay over {} ({}): {}",
        overlay.real.display(),
        output.status,
        stderr.trim().chars().take(300).collect::<String>(),
    )))
}

/// The first mechanism that works, in this order: bubblewrap's own overlay,
/// then the mount step. `Err` (the mount step's reason) when neither does:
/// this computer cannot layer changes over a linked folder.
pub fn choose_overlay_mechanism<E>(
    bwrap_overlay: impl FnOnce() -> Result<(), E>,
    unshare_overlay: impl FnOnce() -> Result<(), E>,
) -> Result<OverlayMechanism, E> {
    if bwrap_overlay().is_ok() {
        return Ok(OverlayMechanism::Bubblewrap);
    }
    unshare_overlay().map(|()| OverlayMechanism::Unshare)
}

/// [`choose_overlay_mechanism`] with the two real probes over the throw-away
/// folders in `overlay`.
pub fn probe_overlay_mechanism(
    bwrap: &Path,
    overlay: &OverlayMount,
) -> Result<OverlayMechanism, DosBoxSandboxError> {
    choose_overlay_mechanism(
        || probe_bwrap_overlay(bwrap, overlay),
        || probe_overlay_sandbox(bwrap, overlay),
    )
}

/// The player's own user and group inside the sandbox when bubblewrap is
/// started by the mount step (which runs as root of its private namespace).
fn player_identity_arguments() -> Vec<OsString> {
    // SAFETY: these calls have no preconditions and cannot fail.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    vec![
        "--uid".into(),
        uid.to_string().into(),
        "--gid".into(),
        gid.to_string().into(),
    ]
}

/// Runs the whole linked-game chain once with `true` instead of DOSBox, over
/// the throw-away folders in `overlay` (its `real` is the game's real folder,
/// which is only ever the read-only lower layer). Proves that this kernel
/// mounts an unprivileged overlay with these two filesystems and that
/// bubblewrap starts inside it. Nothing of the game is changed.
pub fn probe_overlay_sandbox(
    bwrap: &Path,
    overlay: &OverlayMount,
) -> Result<(), DosBoxSandboxError> {
    let unavailable = |why: String| DosBoxSandboxError::Unavailable(why);
    let mut arguments = base_arguments();
    arguments.extend(player_identity_arguments());
    arguments.push("--bind".into());
    arguments.push(overlay.merged.clone().into());
    arguments.push(overlay.real.clone().into());
    arguments.push("--".into());
    arguments.push("/usr/bin/true".into());
    let chain = wrap_in_overlay(
        overlay,
        PreparedProcessCommand {
            executable: bwrap.to_path_buf(),
            arguments,
            working_directory: None,
        },
    )
    .map_err(DosBoxSandboxError::InvalidGrant)?;
    let output = Command::new(&chain.executable)
        .args(&chain.arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| unavailable(format!("{}: {error}", chain.executable.display())))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(unavailable(format!(
        "this computer could not put a private writable layer over the linked game folder {} \
         ({}): {}. A linked game's original is never changed, so without that layer the game \
         is not started from it",
        overlay.real.display(),
        output.status,
        stderr.trim().chars().take(300).collect::<String>(),
    )))
}

fn sandboxed_command_over(
    command: &DosBoxCommand,
    access: &DosBoxHostAccess,
    bwrap: &Path,
    overlay: Option<(&OverlayMount, OverlayMechanism)>,
) -> Result<PreparedProcessCommand, DosBoxSandboxError> {
    let game = command
        .working_directory
        .as_deref()
        .ok_or_else(|| DosBoxSandboxError::InvalidGrant("no game folder to expose".into()))?;
    clean_absolute(game, "game folder")?;
    clean_absolute(&command.executable, "DOSBox executable")?;
    if let Some(why) = executable_refusal(&command.executable) {
        return Err(DosBoxSandboxError::InvalidGrant(why));
    }
    if game.components().count() < 3 {
        return Err(DosBoxSandboxError::InvalidGrant(
            "the game folder is too broad to expose".into(),
        ));
    }
    // Never bind a system location read/write.
    if in_system_location(game) {
        return Err(DosBoxSandboxError::InvalidGrant(
            "the game folder is inside a system location".into(),
        ));
    }
    // Never expose a folder that contains the user's home.
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && home.starts_with(game)
    {
        return Err(DosBoxSandboxError::InvalidGrant(
            "the game folder contains the home folder".into(),
        ));
    }
    // The emulator must not come from the game's own writable folder.
    if command.executable.starts_with(game) {
        return Err(DosBoxSandboxError::InvalidGrant(
            "the DOSBox executable is inside the game folder".into(),
        ));
    }
    // The same rules on the real paths: bubblewrap binds whatever the game path
    // resolves to, so a linked parent folder must not get around them.
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(why) = resolved_game_refusal(game, &command.executable, home.as_deref()) {
        return Err(DosBoxSandboxError::InvalidGrant(why));
    }
    // Bind from the resolved real folder, so what was checked is exactly what
    // is bound even if a link on the path is swapped afterwards. The folder
    // appears inside the sandbox at the path it was given, so `-conf` and the
    // working directory still resolve.
    let real_game = std::fs::canonicalize(game).unwrap_or_else(|_| game.to_path_buf());
    if let Some((overlay, _)) = overlay
        && (overlay.real != real_game || game != real_game)
    {
        return Err(DosBoxSandboxError::InvalidGrant(format!(
            "the overlay was made for {}, not for the game folder {}",
            overlay.real.display(),
            game.display()
        )));
    }
    for path in &access.read_only_paths {
        clean_absolute(path, "granted path")?;
        if path.components().count() < 3
            || path.starts_with(game)
            || game.starts_with(path)
            || path.starts_with(&real_game)
            || real_game.starts_with(path)
        {
            return Err(DosBoxSandboxError::InvalidGrant(format!(
                "granted path {} is too broad or overlaps the game folder",
                path.display()
            )));
        }
    }
    for (key, value) in &access.environment {
        if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
            return Err(DosBoxSandboxError::InvalidGrant(
                "an environment grant is malformed".into(),
            ));
        }
        if key.starts_with("LD_")
            || ["GCONV_PATH", "LOCPATH", "NLSPATH", "TMPDIR"].contains(&key.as_str())
        {
            return Err(DosBoxSandboxError::InvalidGrant(format!(
                "`{key}` could change what code the emulator loads"
            )));
        }
        if key == "PATH" || key == "HOME" {
            return Err(DosBoxSandboxError::InvalidGrant(format!(
                "`{key}` is fixed by the sandbox"
            )));
        }
    }

    let mut arguments = base_arguments();
    if matches!(overlay, Some((_, OverlayMechanism::Unshare))) {
        arguments.extend(player_identity_arguments());
    }
    if !command.executable.starts_with("/usr") {
        arguments.push("--ro-bind".into());
        arguments.push(command.executable.clone().into());
        arguments.push(command.executable.clone().into());
    }
    for path in &access.read_only_paths {
        arguments.push("--ro-bind".into());
        arguments.push(path.clone().into());
        arguments.push(path.clone().into());
    }
    for (key, value) in &access.environment {
        arguments.push("--setenv".into());
        arguments.push(key.into());
        arguments.push(value.into());
    }
    // A linked game: the merged view or bubblewrap's own overlay, never the
    // real folder as a writable bind.
    match overlay {
        Some((overlay, OverlayMechanism::Bubblewrap)) => {
            arguments.extend(bwrap_overlay_arguments(overlay, game));
        }
        Some((overlay, OverlayMechanism::Unshare | OverlayMechanism::FolderCopy)) => {
            arguments.push("--bind".into());
            arguments.push(overlay.merged.clone().into());
            arguments.push(game.into());
        }
        None => {
            arguments.push("--bind".into());
            arguments.push(real_game.into());
            arguments.push(game.into());
        }
    }
    arguments.push("--chdir".into());
    arguments.push(game.into());
    arguments.push("--".into());
    arguments.push(command.executable.clone().into());
    arguments.extend(command.arguments.iter().cloned());

    let sandbox = PreparedProcessCommand {
        executable: bwrap.to_path_buf(),
        arguments,
        working_directory: Some(game.to_path_buf()),
    };
    match overlay {
        Some((overlay, OverlayMechanism::Unshare)) => {
            wrap_in_overlay(overlay, sandbox).map_err(DosBoxSandboxError::InvalidGrant)
        }
        Some((_, OverlayMechanism::Bubblewrap | OverlayMechanism::FolderCopy)) | None => {
            Ok(sandbox)
        }
    }
}

#[cfg(test)]
mod tests;
