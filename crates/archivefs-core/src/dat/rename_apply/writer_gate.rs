//! Mixed-version safety gate for journal-writing work.
//!
//! A build that seals its journals must not create, rewrite, seal or undo any
//! journal while an older EmuWiz that knows nothing about seals is running as
//! the same user: that build could rewrite recovery state behind the seals.
//!
//! Every sealing-capable process registers itself in `sealed-writers/` in the
//! data directory (pid plus kernel start time, so a reused pid never counts).
//! Before any journal write or Undo, the running processes of this user are
//! inspected (read-only, `/proc`). An EmuWiz executable that is not a
//! registered sealing writer closes the gate unless verified to use an isolated
//! default GUI profile. Uncertain profile or process evidence always blocks.
//!
//! Test binaries point `PROC_ROOT_ENV` at an empty private directory before
//! `main`, so tests never inspect real processes; gate tests supply a fake
//! process table there. Both hooks exist only in test builds: a production
//! build always inspects the real `/proc`, and a process table it cannot read
//! closes the gate rather than opening it.

use std::path::{Path, PathBuf};

mod confinement;
mod profile;

/// Why a running EmuWiz is not (yet) shown to be separate from this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Blocked {
    /// It can reach something of this process, or can never be shown not to:
    /// the gate closes at once.
    Conflict(&'static str),
    /// This reading could not be completed, because something changed or was
    /// closed meanwhile. That proves nothing either way: it may be read again
    /// for a moment ([`SETTLE_BOUND`]), and still closes the gate after that.
    Unsettled(&'static str),
}

impl Blocked {
    fn reason(self) -> &'static str {
        match self {
            Self::Conflict(reason) | Self::Unsettled(reason) => reason,
        }
    }
}

/// How long one look at the process table may keep re-reading programs whose
/// evidence would not hold still, all of them together, and how long it waits
/// between two readings.
const SETTLE_BOUND: std::time::Duration = std::time::Duration::from_millis(500);
const SETTLE_PAUSE: std::time::Duration = std::time::Duration::from_millis(5);

/// What a process is to this gate.
enum Peer {
    /// Not another EmuWiz, gone by now, or one that follows the same rules.
    Harmless,
    /// An EmuWiz shown to be separate from this one.
    Separate,
    /// An EmuWiz that could write journals behind this one's back.
    Writer(PathBuf),
}

/// Judges one process; `trusted` says whether it is registered as a build that
/// may share journals with this one. A process that ends, or becomes another
/// program, while it is examined is looked at again: what it was then no
/// longer says anything.
fn judge(
    root: &Path,
    own: u32,
    pid: u32,
    trusted: fn(&Path, u32) -> bool,
    settle_until: &mut Option<std::time::Instant>,
) -> Result<Peer, String> {
    loop {
        let Some(executable) = candidate_executable(&root.join(pid.to_string()))? else {
            return Ok(Peer::Harmless);
        };
        let name = executable
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .trim_end_matches(" (deleted)");
        if !EMUWIZ_EXECUTABLES.contains(&name) || own_helper(root, own, pid) || trusted(root, pid) {
            return Ok(Peer::Harmless);
        }
        let examined = profile::process_identity(root, pid);
        let Err(blocked) = profile::separate(root, pid) else {
            return Ok(Peer::Separate);
        };
        let same = examined.is_some() && profile::process_identity(root, pid) == examined;
        if same && matches!(blocked, Blocked::Conflict(_)) {
            return Ok(Peer::Writer(executable));
        }
        let now = std::time::Instant::now();
        if now >= *settle_until.get_or_insert(now + SETTLE_BOUND) {
            return Ok(Peer::Writer(executable));
        }
        std::thread::sleep(SETTLE_PAUSE);
    }
}

/// Remembers a journal folder or a game folder this process is working on: an
/// unregistered EmuWiz that could write there always closes the gate, however
/// it is sandboxed.
pub(super) fn protect(path: &Path) {
    confinement::protect(path);
}

/// Why a running EmuWiz is not shown by the kernel to be unable to write this
/// process's profile, or the given journal and game folders (`None` when it
/// is shown so). A diagnostic for acceptance probes: it decides nothing and
/// reads only the process's mount table, privileges and open-file names.
pub fn sandbox_diagnostic(pid: u32, folders: &[std::path::PathBuf]) -> Option<&'static str> {
    for folder in folders {
        confinement::protect(folder);
    }
    confinement::why_not_confined(pid)
}

/// Alternate process-table root (default `/proc`). Set by test isolation and
/// compiled only into test builds: an environment variable must never be able
/// to redirect or blind the production inspection.
#[cfg(any(test, feature = "test-support"))]
pub const PROC_ROOT_ENV: &str = "EMUWIZ_WRITER_GATE_PROC_ROOT";
/// Folder (in the data directory) holding sealing-writer registrations.
pub const SEALED_WRITERS_DIR: &str = "sealed-writers";
/// Prefix of the refusal while another EmuWiz runs that is neither registered
/// as sealing its Undo records nor shown to be separate. It says what was found
/// and nothing about its version, which is not looked at.
pub const OLDER_WRITER_RUNNING: &str =
    "another EmuWiz that could write to this library's folders is running";

/// Start of the refusal while a running process cannot be inspected.
const CANNOT_INSPECT: &str = "cannot inspect running process";

/// Executable names of EmuWiz builds that can write journals.
const EMUWIZ_EXECUTABLES: &[&str] = &[
    "emuwiz",
    "emuwiz-gui",
    "emuwiz-v2",
    "archivefs-gui",
    "archivefs",
    "emuwiz-cli",
    "archivefs-cli",
    "emuwiz-r2",
];

/// The protocol a registration declares. Only builds that seal their journals
/// write it.
const PROTOCOL: &str = "sealed-journal-v1";

/// One running process that may write journals without seals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OlderWriter {
    pub pid: u32,
    pub executable: PathBuf,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static PROC_ROOT_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Test support: a fake process table for the current thread only.
#[cfg(any(test, feature = "test-support"))]
pub fn set_process_root_for_this_thread(root: Option<PathBuf>) {
    PROC_ROOT_OVERRIDE.with(|cell| *cell.borrow_mut() = root);
}

/// Whether this thread uses a test process table (results are then never
/// cached across threads).
pub fn process_root_overridden() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    {
        PROC_ROOT_OVERRIDE.with(|cell| cell.borrow().is_some())
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        false
    }
}

fn proc_root() -> PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    {
        if let Some(root) = PROC_ROOT_OVERRIDE.with(|cell| cell.borrow().clone()) {
            return root;
        }
        if let Some(root) = std::env::var_os(PROC_ROOT_ENV) {
            return PathBuf::from(root);
        }
    }
    PathBuf::from("/proc")
}

/// The numbered entries of the process table. An unreadable table is an
/// inspection failure, never "no other EmuWiz is running".
fn process_entries(root: &Path) -> Result<std::fs::ReadDir, String> {
    std::fs::read_dir(root).map_err(|error| {
        format!(
            "cannot inspect running processes ({}: {error}), so organising, renaming and Undo \
             are disabled. Nothing was changed",
            root.display()
        )
    })
}

fn registrations_dir() -> Result<PathBuf, String> {
    // A test's fake process table carries its own registry, so parallel tests
    // never see or sweep each other's records.
    #[cfg(any(test, feature = "test-support"))]
    if let Some(root) = PROC_ROOT_OVERRIDE.with(|cell| cell.borrow().clone()) {
        return Ok(root.join(".sealed-writers"));
    }
    crate::app_dirs::data_path(SEALED_WRITERS_DIR)
        .map_err(|error| format!("cannot resolve the sealed-writer registry: {error}"))
}

/// Kernel start time of a process (field 22 of `stat`), which distinguishes a
/// reused pid from the process that registered.
fn start_time(root: &Path, pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(root.join(pid.to_string()).join("stat")).ok()?;
    // The command name is parenthesised and may contain spaces.
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(19).map(str::to_owned)
}

#[cfg(unix)]
fn same_user(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let own = unsafe { libc::geteuid() };
    std::fs::metadata(path).is_ok_and(|metadata| metadata.uid() == own)
}

#[cfg(not(unix))]
fn same_user(_path: &Path) -> bool {
    true
}

/// The device and inode of a process's running executable.
fn executable_identity(root: &Path, pid: u32) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(root.join(pid.to_string()).join("exe")).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

/// Folder (in the data directory) of builds that understand the `Finalising`
/// and `Finalised` journal states. Separate from `sealed-writers/` on purpose:
/// older sealing builds neither read nor write it, so adding it changes nothing
/// about how they and this build share journals today.
pub const FINALISE_WRITERS_DIR: &str = "finalise-capable-writers";
const FINALISE_PROTOCOL: &str = "finalised-state-v1";
/// Prefix of the refusal while a build that cannot read the Finalise states runs.
pub const FINALISE_INCOMPATIBLE_WRITER: &str =
    "a build that cannot read finalised journals is running";

fn finalise_registrations_dir() -> Result<PathBuf, String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(root) = PROC_ROOT_OVERRIDE.with(|cell| cell.borrow().clone()) {
        return Ok(root.join(".finalise-writers"));
    }
    crate::app_dirs::data_path(FINALISE_WRITERS_DIR)
        .map_err(|error| format!("cannot resolve the finalise-capable registry: {error}"))
}

fn finalise_text(started: &str, (dev, ino): (u64, u64)) -> String {
    format!("protocol={FINALISE_PROTOCOL}\nstart={started}\nexe_dev={dev}\nexe_ino={ino}\n")
}

/// Registers this process as able to read and write the Finalise states.
fn register_finalise_self() -> Result<(), String> {
    let pid = std::process::id();
    let real = Path::new("/proc");
    let (Some(started), Some(identity)) = (start_time(real, pid), executable_identity(real, pid))
    else {
        return Err("cannot identify this process for finalise registration".into());
    };
    let text = finalise_text(&started, identity);
    let dir = finalise_registrations_dir()?;
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create the finalise-capable registry: {error}"))?;
    let path = dir.join(pid.to_string());
    if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
        return Ok(());
    }
    publish_record(&dir, &path, &text)
        .map_err(|error| format!("cannot register this finalise-capable writer: {error}"))
}

/// Writes `text` to a staging file of this call's own, flushes it and renames
/// it over `path`, so a reader sees either the old record or the whole new one.
///
/// The staging file is an exclusively created, randomly named temporary file
/// (`tempfile`, as elsewhere in this crate), so no two calls ever share one,
/// whether threads of this process or a crashed earlier process with a reused
/// pid. A shared per-pid name let one thread rename another's staging file away
/// and fail that thread's registration with `ENOENT`. On any failure only the
/// file this call created is removed, and the error is returned unchanged.
/// The name starts with a dot and is never a bare pid, so registry sweeps and
/// lookups never mistake it for a record.
fn publish_record(dir: &Path, path: &Path, text: &str) -> std::io::Result<()> {
    let mut staging = tempfile::Builder::new()
        .prefix(&format!(".{}.", std::process::id()))
        .suffix(".staging")
        .tempfile_in(dir)?;
    std::io::Write::write_all(&mut staging, text.as_bytes())?;
    staging.as_file().sync_all()?;
    staging
        .persist(path)
        .map(drop)
        .map_err(|failed| failed.error)
}

fn finalise_capable(root: &Path, pid: u32) -> bool {
    let (Some(started), Some(identity)) = (start_time(root, pid), executable_identity(root, pid))
    else {
        return false;
    };
    let text = finalise_text(&started, identity);
    let in_data_dir = finalise_registrations_dir().is_ok_and(|dir| {
        let path = dir.join(pid.to_string());
        std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file())
            && same_user(&path)
            && std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str())
    });
    in_data_dir || runtime_record_matches(FINALISE_WRITERS_DIR, pid, &text)
}

// --------------------------------------------- per-user runtime registry

/// The per-user runtime registry, beside the data-directory ones. Read-only
/// invocations register only here, so they leave nothing in the data
/// directory, yet sealing writers still recognise them. Its location comes
/// from the kernel uid, never the environment; it is used only when every
/// level is a real directory of this user with no group or other access, and
/// EmuWiz never creates the base itself. Records are the same verified text as
/// in the data directory.
const RUNTIME_REGISTRY_NAME: &str = "emuwiz";

fn private_directory(dir: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let own = unsafe { libc::geteuid() };
    std::fs::symlink_metadata(dir).is_ok_and(|metadata| {
        metadata.file_type().is_dir()
            && metadata.uid() == own
            && metadata.permissions().mode() & 0o077 == 0
    })
}

/// `base/emuwiz/<kind>`, created owner-only when `create`; `None` unless every
/// level (including the existing `base`) is private to this user.
fn runtime_registry_in(base: &Path, kind: &str, create: bool) -> Option<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    if !private_directory(base) {
        return None;
    }
    let mut dir = base.to_path_buf();
    for level in [RUNTIME_REGISTRY_NAME, kind] {
        dir.push(level);
        if create {
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return None,
            }
        }
        if !private_directory(&dir) {
            return None;
        }
    }
    Some(dir)
}

fn runtime_base() -> PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    {
        let fake = PROC_ROOT_OVERRIDE
            .with(|cell| cell.borrow().clone())
            .or_else(|| std::env::var_os(PROC_ROOT_ENV).map(PathBuf::from));
        if let Some(root) = fake {
            // A fake process table carries its own private runtime base.
            use std::os::unix::fs::DirBuilderExt;
            let base = root.join(".runtime");
            let _ = std::fs::DirBuilder::new().mode(0o700).create(&base);
            return base;
        }
    }
    PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }))
}

/// Whether `pid` holds a matching record of `kind` in the runtime registry;
/// a plain record that does not match (stale or forged) is removed.
fn runtime_record_matches(kind: &str, pid: u32, expected: &str) -> bool {
    let Some(dir) = runtime_registry_in(&runtime_base(), kind, false) else {
        return false;
    };
    let path = dir.join(pid.to_string());
    let plain = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file());
    let honoured = plain
        && same_user(&path)
        && std::fs::read_to_string(&path).ok().as_deref() == Some(expected);
    if plain && !honoured {
        let _ = std::fs::remove_file(&path);
    }
    honoured
}

/// Writes one record atomically (a private file renamed into place).
fn write_record(dir: &Path, pid: u32, text: &str) -> Result<(), String> {
    let path = dir.join(pid.to_string());
    if std::fs::read_to_string(&path).ok().as_deref() == Some(text) {
        return Ok(());
    }
    publish_record(dir, &path, text)
        .map_err(|error| format!("cannot register this read-only EmuWiz: {error}"))
}

/// Registers a read-only invocation (no journal work is expected) in the
/// per-user runtime registry only: no seal store and nothing in the data
/// directory. Fails when that registry is unavailable; the caller then runs
/// unregistered (a concurrent writer fails closed) and never falls back to the
/// data directory. Any journal work this process does still passes [`check`],
/// which registers it in the data directory first.
pub fn register_reader_at_startup() -> Result<Registration, String> {
    let pid = std::process::id();
    let real = Path::new("/proc");
    let (Some(started), Some(identity)) = (start_time(real, pid), executable_identity(real, pid))
    else {
        return Err("cannot identify this process for registration".into());
    };
    let base = runtime_base();
    let (Some(sealed), Some(finalise)) = (
        runtime_registry_in(&base, SEALED_WRITERS_DIR, true),
        runtime_registry_in(&base, FINALISE_WRITERS_DIR, true),
    ) else {
        return Err("no private per-user runtime directory".into());
    };
    write_record(&sealed, pid, &registration_text(&started, identity))?;
    write_record(&finalise, pid, &finalise_text(&started, identity))?;
    Ok(Registration {
        path: sealed.join(pid.to_string()),
    })
}

/// Inspect candidate identity without interpreting an unreadable live process
/// as absent. ENOENT on `exe` alone also occurs for zombies and is not proof
/// that the process directory has disappeared.
fn candidate_executable(process: &Path) -> Result<Option<PathBuf>, String> {
    use std::os::unix::fs::MetadataExt;
    let inspection_error = |error| {
        format!(
            "{CANNOT_INSPECT} {} ({}): {error}; journal work is disabled. Nothing was changed",
            process.display(),
            describe_process(process)
        )
    };
    let metadata = match std::fs::metadata(process) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(inspection_error(error)),
    };
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Ok(None);
    }
    match read_executable_link(process) {
        Ok(executable) => Ok(Some(executable)),
        Err(error) => {
            if std::fs::metadata(process).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                return Ok(None);
            }
            // The kernel hides `exe` from its own user only for a
            // non-dumpable process. EmuWiz never is one, so only the listed
            // system programs, matched on kernel evidence as well as their
            // names, are passed over. Every other hidden process refuses.
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                if known_hidden_program(process).is_some() {
                    return Ok(None);
                }
                match hidden_process_kind(process) {
                    HiddenKind::NotEmuwiz => return Ok(None),
                    HiddenKind::MaybeEmuwiz => {
                        return Err(format!(
                            "{HIDDEN_WRITER_RUNNING} (PID {}, {}) and EmuWiz cannot look inside \
                             it. Close that EmuWiz window or terminal copy, then try again. \
                             Organising, renaming and Undo are disabled until then. Nothing was \
                             changed",
                            process.file_name().and_then(|n| n.to_str()).unwrap_or("?"),
                            describe_process(process)
                        ));
                    }
                    HiddenKind::Unknown => {}
                }
            }
            let zombie = || {
                std::fs::read_to_string(process.join("stat"))
                    .ok()
                    .and_then(|stat| {
                        stat.rsplit_once(')')
                            .map(|(_, rest)| rest.split_whitespace().next() == Some("Z"))
                    })
                    .unwrap_or(false)
            };
            if zombie() {
                return Ok(None);
            }
            // A process that is in the middle of exiting has already given up
            // its program (`exe` is NotFound) but is not yet a zombie and not
            // yet gone. That lasts moments: wait, briefly and boundedly, for
            // it to finish exiting. One that stays alive without a readable
            // program still refuses.
            if error.kind() == std::io::ErrorKind::NotFound {
                for _ in 0..EXITING_PROCESS_CHECKS {
                    std::thread::sleep(EXITING_PROCESS_PAUSE);
                    if let Ok(executable) = read_executable_link(process) {
                        return Ok(Some(executable));
                    }
                    if std::fs::metadata(process)
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                        || zombie()
                    {
                        return Ok(None);
                    }
                }
            }
            Err(inspection_error(error))
        }
    }
}

/// Prefix of the refusal for a running process that hides its program but
/// looks like EmuWiz.
pub const HIDDEN_WRITER_RUNNING: &str = "another copy of EmuWiz seems to be running";

enum HiddenKind {
    /// Name and command line are readable and nothing mentions EmuWiz.
    NotEmuwiz,
    /// Its name or command line mentions EmuWiz.
    MaybeEmuwiz,
    /// Name or command line cannot be read: nothing can show it is not EmuWiz.
    Unknown,
}

/// Classifies a same-user process whose `exe` the kernel hides, from evidence
/// that does not need `exe`: `comm` and `cmdline` are readable for any process
/// of the user. The kernel hides `exe` from its own user only for a
/// non-dumpable process (set-id or file-capability programs, programs that
/// switch off dumping, some sandboxes and security modules). EmuWiz is never
/// one, so a hidden process whose name and whole command line do not mention
/// EmuWiz cannot be an EmuWiz writer. One that does mention it, or whose
/// name or command line cannot be read, still closes the gate.
fn hidden_process_kind(process: &Path) -> HiddenKind {
    let (Some(comm), Some(arguments)) = (command_name(process), arguments(process)) else {
        return HiddenKind::Unknown;
    };
    if names_emuwiz(&comm) || program_identity(&arguments).is_some_and(|name| names_emuwiz(&name)) {
        // A Python helper of this repository's build tooling is not a journal
        // writer. It is passed over only on positive evidence from the file
        // system (see `is_build_housekeeping_script`); anything short of that
        // keeps the refusal.
        if is_build_housekeeping_script(process, &comm, &arguments) {
            HiddenKind::NotEmuwiz
        } else {
            HiddenKind::MaybeEmuwiz
        }
    } else {
        HiddenKind::NotEmuwiz
    }
}

/// Python flags that change no program and take no value, alone or combined
/// (`-I`, `-IB`, `-OO`).
fn is_plain_python_flag(flag: &str) -> bool {
    flag.len() > 1 && flag.starts_with('-') && flag[1..].chars().all(|c| "IBEsSuOqPb".contains(c))
}

/// Scripts of this repository's build tooling that carry an EmuWiz name
/// without being EmuWiz (`scripts/emuwiz-cargo-retention`, started by
/// `scripts/cargo-iso` after builds). They are Python programs: they never open
/// the library or a journal, and any EmuWiz binary they start is a process of
/// its own that this gate inspects by itself.
const BUILD_HOUSEKEEPING_SCRIPTS: &[&str] = &["emuwiz-cargo-retention", "emuwiz-cargo-maintain"];

/// Where `scripts/emuwiz-cargo-stage-install` installs the build-cache
/// maintenance for a system service, and the programs it puts there.
const INSTALLED_HOUSEKEEPING_FOLDER: &str = "/usr/local/libexec/emuwiz-cargo-maintain";
const INSTALLED_HOUSEKEEPING_SCRIPTS: &[&str] = &[
    "emuwiz-cargo-maintain",
    "emuwiz-cargo-retention",
    "emuwiz-cargo-retire",
];

/// Whether a hidden process already shown to be a Python interpreter running
/// `script` is the installed build-cache maintenance. Its system service starts
/// it as root and it then works as this user, which is why the kernel hides its
/// program. Every one of these must hold:
///
/// * the script is given by its exact installed path;
/// * root started the process and still holds it (see [`lent_by_root`]), which
///   no EmuWiz this user starts can show;
/// * the script and every folder above it belong to root and nobody else can
///   write to them, so the name cannot stand for another program;
/// * the file is a Python script.
fn is_installed_housekeeping_script(
    process: &Path,
    arguments: &[String],
    name: &str,
    script: &str,
) -> bool {
    INSTALLED_HOUSEKEEPING_SCRIPTS.contains(&name)
        && script == format!("{INSTALLED_HOUSEKEEPING_FOLDER}/{name}")
        && lent_by_root(process, arguments)
        && only_root_can_change(Path::new(script))
        && is_python_script(&on_system(Path::new(script)))
}

/// Whether root started this process and only lent it to this user: its real
/// and saved user are root. A child it has just forked gives root up a moment
/// before it starts its own program; until then it still shows its parent's
/// command line, and the parent is the evidence.
fn lent_by_root(process: &Path, arguments_of_process: &[String]) -> bool {
    let held_by_root = |process: &Path| {
        status_fields(process, "Uid:")
            .is_some_and(|ids| ids.len() == 4 && ids[0] == "0" && ids[2] == "0")
    };
    held_by_root(process)
        || parent_pid(process)
            .zip(process.parent())
            .map(|(pid, root)| root.join(pid.to_string()))
            .is_some_and(|parent| {
                held_by_root(&parent) && arguments(&parent).as_deref() == Some(arguments_of_process)
            })
}

/// Whether the file at `path` and every folder above it are real (no links),
/// belong to root and can be written by nobody else.
fn only_root_can_change(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    path.is_absolute()
        && path.ancestors().enumerate().all(|(above, part)| {
            std::fs::symlink_metadata(on_system(part)).is_ok_and(|meta| {
                let right_kind = if above == 0 {
                    meta.is_file()
                } else {
                    meta.is_dir()
                };
                right_kind && meta.uid() == system_owner() && meta.mode() & 0o022 == 0
            })
        })
}

#[cfg(test)]
thread_local! {
    /// A test's model of the system's own files: the folder that stands for
    /// `/`, and the user id that stands for root.
    static SYSTEM_FILES: std::cell::RefCell<Option<(PathBuf, u32)>> =
        const { std::cell::RefCell::new(None) };
}

/// Where a system path is looked up: itself, or inside a test's model.
fn on_system(path: &Path) -> PathBuf {
    #[cfg(test)]
    if let Some(root) = SYSTEM_FILES.with(|cell| cell.borrow().as_ref().map(|(r, _)| r.clone())) {
        return root.join(path.strip_prefix("/").unwrap_or(path));
    }
    path.to_path_buf()
}

/// The user id that owns system files: root, or a test's stand-in.
fn system_owner() -> u32 {
    #[cfg(test)]
    if let Some(owner) = SYSTEM_FILES.with(|cell| cell.borrow().as_ref().map(|(_, o)| *o)) {
        return owner;
    }
    0
}

/// Whether the file's first line is a `#!` line naming Python.
fn is_python_script(path: &Path) -> bool {
    let mut head = [0u8; 128];
    let read = std::fs::File::open(path)
        .and_then(|mut file| std::io::Read::read(&mut file, &mut head))
        .unwrap_or(0);
    let first_line = head[..read]
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or(&[]);
    python_shebang(first_line)
}

/// Whether a same-user process with an unreadable `exe` is a Python
/// interpreter running one of [`BUILD_HOUSEKEEPING_SCRIPTS`]. The script's name
/// is never enough on its own, because a misnamed or planted program must not
/// open the gate. Every one of these must hold, and any that cannot be
/// established (an unreadable working directory, a missing or moved script)
/// means "not proven", so the process still refuses:
///
/// * argv[0] is a Python interpreter and the script is its first non-option
///   argument;
/// * the kernel's `comm` is the interpreter or the script's own (truncated)
///   name, as for a script started through its `#!` line;
/// * the script resolves (symlinks followed, relative to the process's own
///   working directory) to a regular file with that same name, in a `scripts`
///   folder directly inside a source checkout (`.git` beside it), owned by
///   this user and not writable by anyone else;
/// * the file really is a Python script: its first line is a `#!` line naming
///   Python, so an EmuWiz binary or a shell wrapper renamed to the same
///   name does not qualify.
///
/// The copy installed for a system service is not in a checkout and is judged
/// by [`is_installed_housekeeping_script`] instead.
fn is_build_housekeeping_script(process: &Path, comm: &str, arguments: &[String]) -> bool {
    let Some(interpreter) = arguments
        .first()
        .and_then(|argument| Path::new(argument).file_name())
        .and_then(|name| name.to_str())
    else {
        return false;
    };
    if !interpreter.starts_with("python") {
        return false;
    }
    // Only plain mode flags may precede the script. An option that takes a
    // value or runs other code (-c, -m, -W x, -X x, a bare - for stdin, ...)
    // means the script name is not the program that runs.
    let Some(script) = arguments.get(1..).and_then(|rest| {
        rest.iter()
            .position(|argument| !argument.starts_with('-'))
            .filter(|at| rest[..*at].iter().all(|flag| is_plain_python_flag(flag)))
            .map(|at| rest[at].as_str())
    }) else {
        return false;
    };
    let Some(name) = Path::new(script).file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    // `comm` is at most 15 bytes: the interpreter, or the script's name cut off.
    if !(comm.starts_with("python") || (!comm.is_empty() && name.starts_with(comm))) {
        return false;
    }
    if is_installed_housekeeping_script(process, arguments, name, script) {
        return true;
    }
    if !BUILD_HOUSEKEEPING_SCRIPTS.contains(&name) {
        return false;
    }
    let path = if Path::new(script).is_absolute() {
        PathBuf::from(script)
    } else {
        match std::fs::read_link(process.join("cwd")) {
            Ok(cwd) => cwd.join(script),
            Err(_) => return false,
        }
    };
    let Ok(real) = std::fs::canonicalize(&path) else {
        return false;
    };
    if real.file_name().and_then(|n| n.to_str()) != Some(name) {
        return false;
    }
    let Some(folder) = real.parent() else {
        return false;
    };
    if folder.file_name().and_then(|n| n.to_str()) != Some("scripts") {
        return false;
    }
    if !folder
        .parent()
        .is_some_and(|root| root.join(".git").exists())
    {
        return false;
    }
    let Ok(metadata) = std::fs::metadata(&real) else {
        return false;
    };
    // The script, its folder and the checkout must be this user's and not
    // writable by anyone else, or the script could be swapped under its name.
    let accounts = account_files(process);
    for directory in [folder, folder.parent().unwrap_or(folder)] {
        match std::fs::metadata(directory) {
            Ok(meta) if meta.is_dir() && only_owner_can_write(directory, &accounts) => {}
            _ => return false,
        }
    }
    if !metadata.is_file() || !only_owner_can_write(&real, &accounts) {
        return false;
    }
    is_python_script(&real)
}

/// The group and passwd files used to prove a group private. A test's fake
/// process table carries its own copies; a missing or unreadable file means
/// "cannot show it", which refuses.
fn account_files(process: &Path) -> crate::only_owner_writes::Accounts {
    if process_root_overridden() {
        let root = process.parent().unwrap_or(process);
        crate::only_owner_writes::Accounts {
            group_file: root.join(".etc-group"),
            passwd_file: root.join(".etc-passwd"),
        }
    } else {
        crate::only_owner_writes::Accounts::system()
    }
}

/// Whether nobody but this user can change the file or folder at `path`:
/// the one shared rule (owned by this user, never world-writable, and
/// group-writable only through the user's own provably private group with no
/// access list).
fn only_owner_can_write(path: &Path, accounts: &crate::only_owner_writes::Accounts) -> bool {
    use crate::only_owner_writes::{Facts, Who, acl_of_path, judge};
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    judge(
        Facts::of(&meta),
        || acl_of_path(path),
        false,
        Who::this_process(),
        accounts,
    )
    .is_safe()
}

/// A strict `#!` line: the interpreter is `python*` (or `env` followed by a
/// `python*` program, with plain options only), nothing else.
fn python_shebang(line: &[u8]) -> bool {
    let Some(rest) = line.strip_prefix(b"#!") else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(rest) else {
        return false;
    };
    let mut words = text.split_whitespace();
    let base = |word: &str| word.rsplit('/').next().unwrap_or("").to_owned();
    // `python`, `python3`, `python3.12`: nothing that merely starts with it.
    let python_name = |name: &str| {
        name == "python"
            || name.strip_prefix("python3").is_some_and(|rest| {
                rest.is_empty()
                    || rest
                        .strip_prefix('.')
                        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            })
    };
    let Some(first) = words.next() else {
        return false;
    };
    let first = base(first);
    if first == "env" {
        let rest: Vec<&str> = words.collect();
        let program = rest.iter().find(|word| !word.starts_with('-'));
        return rest.len() <= 2
            && rest.iter().all(|word| !word.contains('='))
            && program.is_some_and(|word| !word.contains('/') && python_name(word));
    }
    python_name(&first) && words.all(|word| word.starts_with('-'))
}

/// Whether a program name is EmuWiz's own: it starts with `emuwiz` or
/// `archivefs` (`emuwiz`, `emuwiz-gui`, `archivefs-cli`, `emuwiz-launch.sh`).
fn names_emuwiz(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("emuwiz") || name.starts_with("archivefs")
}

/// The program a process itself is: the file name of argv[0], and for a
/// shell or script interpreter the file name of its script (first argument
/// that is not an option). Directory components and later arguments are
/// never the process's identity: an emulator wrapper script started from a
/// folder that happens to be named emuwiz is not EmuWiz.
fn program_identity(arguments: &[String]) -> Option<String> {
    let file_name = |path: &str| {
        Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
    };
    let program = file_name(arguments.first()?)?;
    let interpreter = matches!(
        program.as_str(),
        "sh" | "dash" | "bash" | "zsh" | "ash" | "ksh" | "fish" | "env" | "perl" | "ruby"
    ) || program.starts_with("python");
    if !interpreter {
        return Some(program);
    }
    interpreter_script(arguments)
        .and_then(file_name)
        .or(Some(program))
}

/// The script an interpreter runs: its first argument that is not an option.
fn interpreter_script(arguments: &[String]) -> Option<&str> {
    arguments
        .get(1..)?
        .iter()
        .find(|argument| !argument.starts_with('-') && !argument.contains('='))
        .map(String::as_str)
}

/// How long an exiting process is given to finish exiting (100 x 5 ms).
const EXITING_PROCESS_CHECKS: u32 = 100;
const EXITING_PROCESS_PAUSE: std::time::Duration = std::time::Duration::from_millis(5);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static HIDDEN_EXECUTABLES: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Test support: make `exe` of a fake process report PermissionDenied, as the
/// kernel does for a non-dumpable process, whoever runs the test.
#[cfg(any(test, feature = "test-support"))]
pub fn hide_executable_for_this_thread(process: Option<PathBuf>) {
    HIDDEN_EXECUTABLES.with(|cell| match process {
        Some(process) => cell.borrow_mut().push(process),
        None => cell.borrow_mut().clear(),
    });
}

/// The running executable of a process (`/proc/<pid>/exe`).
fn read_executable_link(process: &Path) -> std::io::Result<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    if HIDDEN_EXECUTABLES.with(|cell| cell.borrow().iter().any(|hidden| hidden == process)) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    std::fs::read_link(process.join("exe"))
}

/// The kernel's short name of a process (`comm`).
fn command_name(process: &Path) -> Option<String> {
    let text = std::fs::read_to_string(process.join("comm")).ok()?;
    let name = text.strip_suffix('\n').unwrap_or(&text);
    (!name.is_empty()).then(|| name.to_owned())
}

/// The arguments of a process. `cmdline` is NUL-separated, never split on
/// spaces: a program path may contain them.
fn arguments(process: &Path) -> Option<Vec<String>> {
    let bytes = std::fs::read(process.join("cmdline")).ok()?;
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
    let arguments = bytes
        .split(|b| *b == 0)
        .map(|argument| String::from_utf8(argument.to_vec()).ok())
        .collect::<Option<Vec<_>>>()?;
    arguments
        .first()
        .is_some_and(|first| !first.is_empty())
        .then_some(arguments)
}

/// The parent pid of a process (field 4 of `stat`).
fn parent_pid(process: &Path) -> Option<u32> {
    let stat = std::fs::read_to_string(process.join("stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// Whether `pid` is a helper this process started from its own program file
/// (the core probe, the storage probe, a manual's pages, a disc's check).
/// Such a child is this build at work: it is this process's child and runs the
/// very file this process runs, so it cannot be an older EmuWiz. (The window
/// EmuWiz opens with `--legacy` is such a child too, until it registers.)
/// Another program file, or another parent, is judged exactly as before.
fn own_helper(root: &Path, own: u32, pid: u32) -> bool {
    let own_program = executable_identity(root, own);
    own_program.is_some()
        && parent_pid(&root.join(pid.to_string())) == Some(own)
        && executable_identity(root, pid) == own_program
}

/// One `Uid:`/`Gid:`/`CapPrm:` line of `status`, as its fields.
fn status_fields(process: &Path, key: &str) -> Option<Vec<String>> {
    let status = std::fs::read_to_string(process.join("status")).ok()?;
    let line = status.lines().find_map(|line| line.strip_prefix(key))?;
    Some(line.split_whitespace().map(str::to_owned).collect())
}

/// Who a process is, for a refusal the user can act on.
fn describe_process(process: &Path) -> String {
    let name = command_name(process).unwrap_or_else(|| "name unreadable".to_owned());
    match arguments(process) {
        Some(arguments) => format!("{name:?}, started as {:?}", arguments[0]),
        None => format!("{name:?}, command line unreadable"),
    }
}

fn mentions_emuwiz(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("emuwiz") || text.contains("archivefs")
}

/// How argv[0] of a listed program must look.
enum StartedAs {
    /// A program path or bare name with exactly this file name.
    Program(&'static str),
    /// A title the program gives itself, starting with this text.
    Title(&'static str),
}

/// Kernel evidence, beyond names, of why a listed program is hidden.
enum Evidence {
    /// Started by PID 1 with this as its only argument.
    ChildOfInit(&'static str),
    /// Its parent is the user manager (an entry with `ChildOfInit`).
    ChildOfUserManager,
    /// Started by the user manager with this as its only argument, as a
    /// systemd user service.
    ServiceOfUserManager(&'static str),
    /// Its parent is a root-owned process of this name.
    ChildOfRoot(&'static str),
    /// Its parent is a process of this name.
    ChildOf(&'static str),
    /// Its saved group differs from its real group: it was started from a
    /// set-group-id file.
    SetGroupId,
    /// It holds permitted capabilities: it was started from a file with
    /// capabilities.
    FileCapabilities,
}

/// A program known to hide its executable from its own user. EmuWiz is never
/// set-uid, set-gid or capability-bearing and never makes itself non-dumpable,
/// so it cannot be hidden; this list exists only so ordinary system programs
/// do not disable journal work. Names alone are never enough: each entry also
/// needs kernel evidence for why it is hidden.
struct HiddenProgram {
    comm: &'static str,
    started_as: StartedAs,
    evidence: Evidence,
    /// Why the kernel hides it.
    #[allow(dead_code)]
    reason: &'static str,
}

const HIDDEN_PROGRAMS: &[HiddenProgram] = &[
    HiddenProgram {
        comm: "systemd",
        started_as: StartedAs::Program("systemd"),
        evidence: Evidence::ChildOfInit("--user"),
        reason: "the user manager is started by PID 1 as root and switches to this user \
                 without starting a new program",
    },
    HiddenProgram {
        comm: "(sd-pam)",
        started_as: StartedAs::Title("(sd-pam)"),
        evidence: Evidence::ChildOfUserManager,
        reason: "the user manager's PAM helper is forked before the switch to this user and \
                 never starts a new program",
    },
    HiddenProgram {
        comm: "sshd",
        started_as: StartedAs::Title("sshd: "),
        evidence: Evidence::ChildOfRoot("sshd"),
        reason: "an OpenSSH session is forked by the root daemon and switches to this user \
                 without starting a new program",
    },
    HiddenProgram {
        comm: "sftp-server",
        started_as: StartedAs::Program("sftp-server"),
        evidence: Evidence::ChildOf("sshd"),
        reason: "OpenSSH's SFTP server turns off tracing of itself when it starts",
    },
    HiddenProgram {
        comm: "ssh-agent",
        started_as: StartedAs::Program("ssh-agent"),
        evidence: Evidence::SetGroupId,
        reason: "ssh-agent is installed set-group-id and also turns off tracing of itself",
    },
    HiddenProgram {
        comm: "gpg-agent",
        started_as: StartedAs::Program("gpg-agent"),
        evidence: Evidence::ServiceOfUserManager("--supervised"),
        reason: "GnuPG's agent calls prctl(PR_SET_DUMPABLE, 0) at start-up to protect keys \
                 (seen in the installed 2.4.4 binary); this is how its systemd user service \
                 starts it",
    },
    HiddenProgram {
        comm: "sunshine",
        started_as: StartedAs::Program("sunshine"),
        evidence: Evidence::FileCapabilities,
        reason: "Sunshine is installed with file capabilities for screen capture",
    },
];

impl HiddenProgram {
    fn matches(&self, root: &Path, process: &Path, comm: &str, arguments: &[String]) -> bool {
        let first = &arguments[0];
        let started_as = match self.started_as {
            StartedAs::Program(name) => {
                Path::new(first).file_name().and_then(|n| n.to_str()) == Some(name)
            }
            StartedAs::Title(prefix) => first.starts_with(prefix),
        };
        if comm != self.comm || !started_as {
            return false;
        }
        let parent = || parent_pid(process).map(|pid| (pid, root.join(pid.to_string())));
        let child_of_user_manager = || {
            parent().is_some_and(|(pid, parent)| {
                pid != 1
                    && known_hidden_program_in(root, &parent)
                        .is_some_and(|program| matches!(program.evidence, Evidence::ChildOfInit(_)))
            })
        };
        match self.evidence {
            Evidence::ChildOfInit(argument) => {
                parent_pid(process) == Some(1) && arguments[1..] == [argument.to_owned()]
            }
            Evidence::ChildOfUserManager => child_of_user_manager(),
            Evidence::ServiceOfUserManager(argument) => {
                child_of_user_manager() && arguments[1..] == [argument.to_owned()]
            }
            Evidence::ChildOfRoot(name) => parent().is_some_and(|(_, parent)| {
                use std::os::unix::fs::MetadataExt;
                command_name(&parent).as_deref() == Some(name)
                    && std::fs::metadata(&parent).is_ok_and(|m| m.uid() == 0)
            }),
            Evidence::ChildOf(name) => {
                parent().is_some_and(|(_, parent)| command_name(&parent).as_deref() == Some(name))
            }
            Evidence::SetGroupId => {
                status_fields(process, "Gid:").is_some_and(|gid| gid.len() >= 3 && gid[0] != gid[2])
            }
            Evidence::FileCapabilities => status_fields(process, "CapPrm:").is_some_and(|caps| {
                caps.first()
                    .and_then(|caps| u64::from_str_radix(caps, 16).ok())
                    .is_some_and(|caps| caps != 0)
            }),
        }
    }
}

/// The listed program a hidden process is, if its name, start and kernel
/// evidence all match one entry and nothing about it mentions EmuWiz.
fn known_hidden_program(process: &Path) -> Option<&'static HiddenProgram> {
    known_hidden_program_in(process.parent()?, process)
}

fn known_hidden_program_in(root: &Path, process: &Path) -> Option<&'static HiddenProgram> {
    let comm = command_name(process)?;
    let arguments = arguments(process)?;
    if mentions_emuwiz(&comm) || mentions_emuwiz(&arguments[0]) {
        return None;
    }
    HIDDEN_PROGRAMS
        .iter()
        .find(|program| program.matches(root, process, &comm, &arguments))
}

/// Running EmuWiz processes of this user (other than this one) that cannot
/// read the Finalise states: any process that is not a verified
/// finalise-capable registrant, sealing or not. Read-only, for display: an
/// unreadable process table lists none here, but the gate itself refuses.
pub fn finalise_incompatible_writers() -> Vec<OlderWriter> {
    try_finalise_incompatible_writers().unwrap_or_default()
}

fn try_finalise_incompatible_writers() -> Result<Vec<OlderWriter>, String> {
    let root = proc_root();
    let own = std::process::id();
    let entries = process_entries(&root)?;
    let mut found = Vec::new();
    let mut settle_until = None;
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot inspect running processes: {error}; journal work is disabled. Nothing was changed"))?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        if let Peer::Writer(executable) =
            judge(&root, own, pid, finalise_capable, &mut settle_until)?
        {
            found.push(OlderWriter { pid, executable });
        }
    }
    found.sort_by_key(|writer| writer.pid);
    Ok(found)
}

/// The gate for any journal move into, within or out of the Finalise states.
/// Stricter than [`check`]: besides the sealing requirement, every other
/// running EmuWiz of this user must be a registered build that understands
/// `Finalising`/`Finalised`. A build that does not would fail closed on such a
/// journal (it cannot parse it), but finalising never starts while one runs, so
/// no older process can be mid-operation on a journal that is being finalised.
pub fn check_finalise() -> Result<(), String> {
    check()?;
    register_finalise_self()?;
    let incompatible = try_finalise_incompatible_writers()?;
    if incompatible.is_empty() {
        return Ok(());
    }
    let list = incompatible
        .iter()
        .map(|writer| format!("{} (PID {})", writer.executable.display(), writer.pid))
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "{FINALISE_INCOMPATIBLE_WRITER}: {list}. Close it before finalising a replacement. Nothing was changed"
    ))
}

fn registration_text(started: &str, (dev, ino): (u64, u64)) -> String {
    format!("protocol={PROTOCOL}\nstart={started}\nexe_dev={dev}\nexe_ino={ino}\n")
}

/// Registers this process as a sealing writer, atomically (a private file
/// renamed into place). Idempotent.
fn register_self() -> Result<(), String> {
    let pid = std::process::id();
    let real = Path::new("/proc");
    let (Some(started), Some(identity)) = (start_time(real, pid), executable_identity(real, pid))
    else {
        return Err("cannot identify this process for writer registration".into());
    };
    let text = registration_text(&started, identity);
    let dir = registrations_dir()?;
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create the sealed-writer registry: {error}"))?;
    let path = dir.join(pid.to_string());
    if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
        return Ok(());
    }
    publish_record(&dir, &path, &text)
        .map_err(|error| format!("cannot register this sealing writer: {error}"))
}

/// Held by a running sealing-capable program; removes its registration when
/// the program ends normally. A crashed program's record is recognised as
/// stale (another start time or no such process) and removed later.
pub struct Registration {
    path: PathBuf,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let pid = std::process::id().to_string();
        let _ = std::fs::remove_file(&self.path);
        if let Ok(dir) = finalise_registrations_dir() {
            let _ = std::fs::remove_file(dir.join(&pid));
        }
        for kind in [SEALED_WRITERS_DIR, FINALISE_WRITERS_DIR] {
            if let Some(dir) = runtime_registry_in(&runtime_base(), kind, false) {
                let _ = std::fs::remove_file(dir.join(&pid));
            }
        }
    }
}

/// Registers this program at startup, before any Apply or Undo is admitted,
/// once it has confirmed it can run the sealed-journal protocol (its seal
/// store opens and is prepared).
pub fn register_at_startup() -> Result<Registration, String> {
    super::seal::self_check()?;
    register_self()?;
    register_finalise_self()?;
    // The record in the data directory is seen only by an EmuWiz with the same
    // data directory. This program seals its journals whatever its directory
    // is, so it also says so where every EmuWiz of this user looks; without
    // that, a copy with folders of its own looked like an older build to the
    // installed one. Best effort: without it the other proofs still decide.
    let _ = register_reader_at_startup().map(std::mem::forget);
    Ok(Registration {
        path: registrations_dir()?.join(std::process::id().to_string()),
    })
}

/// A registration is honoured only while it declares the sealed protocol and
/// matches the live process: same kernel start time and the same running
/// executable. A marker without those facts, a reused pid or a different
/// program is not a sealing writer. (A hostile process of the same user can
/// still forge one; it could equally edit the journals and seals themselves.)
fn registered(root: &Path, pid: u32) -> bool {
    let Ok(dir) = registrations_dir() else {
        return false;
    };
    let path = dir.join(pid.to_string());
    let plain =
        std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file());
    let (Some(started), Some(identity)) = (start_time(root, pid), executable_identity(root, pid))
    else {
        return false;
    };
    let honoured = plain
        && same_user(&path)
        && std::fs::read_to_string(&path).ok().as_deref()
            == Some(registration_text(&started, identity).as_str());
    if !honoured && plain {
        // Stale (crashed or reused pid) or not a real registration.
        let _ = std::fs::remove_file(&path);
    }
    honoured
        || runtime_record_matches(
            SEALED_WRITERS_DIR,
            pid,
            &registration_text(&started, identity),
        )
}

/// Removes registrations whose process no longer exists.
fn sweep_stale(root: &Path) {
    for dir in [registrations_dir(), finalise_registrations_dir()]
        .into_iter()
        .flatten()
    {
        sweep_dir(root, &dir);
    }
    let base = runtime_base();
    for kind in [SEALED_WRITERS_DIR, FINALISE_WRITERS_DIR] {
        if let Some(dir) = runtime_registry_in(&base, kind, false) {
            sweep_dir(root, &dir);
        }
    }
}

fn sweep_dir(root: &Path, dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != std::process::id() && !root.join(pid.to_string()).exists() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Running EmuWiz processes of this user that are not registered sealing
/// writers. Read-only, for display: an
/// unreadable process table lists none here, but the gate itself refuses.
pub fn older_writers() -> Vec<OlderWriter> {
    try_older_writers()
        .map(|(writers, _)| writers)
        .unwrap_or_default()
}

fn try_older_writers() -> Result<(Vec<OlderWriter>, bool), String> {
    let root = proc_root();
    let own = std::process::id();
    let entries = process_entries(&root)?;
    let mut found = Vec::new();
    let mut settle_until = None;
    let mut excluded_profile = false;
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot inspect running processes: {error}; journal work is disabled. Nothing was changed"))?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        match judge(&root, own, pid, registered, &mut settle_until)? {
            Peer::Harmless => {}
            Peer::Separate => excluded_profile = true,
            Peer::Writer(executable) => found.push(OlderWriter { pid, executable }),
        }
    }
    found.sort_by_key(|writer| writer.pid);
    Ok((found, excluded_profile))
}

/// Opens the gate for journal work, or explains which older EmuWiz must be
/// closed first. Registers this process as a sealing writer when open.
pub fn check() -> Result<(), String> {
    let answer = check_unlogged();
    // The only trace a refusal leaves: the journal it kept from being written
    // cannot say why it stops there.
    if let Err(refusal) = &answer {
        log::warn!("Undo records cannot be written now: {refusal}");
    }
    answer
}

fn check_unlogged() -> Result<(), String> {
    static OPEN_UNTIL: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let now = std::time::Instant::now();
    let cacheable = !process_root_overridden();
    if cacheable
        && OPEN_UNTIL
            .lock()
            .ok()
            .and_then(|guard| *guard)
            .is_some_and(|until| now < until)
    {
        return Ok(());
    }
    // Inspect first: with an unreadable table every peer would look gone, and
    // sweeping would delete live registrations.
    let root = proc_root();
    process_entries(&root)?;
    sweep_stale(&root);
    let (older, excluded_profile) = try_older_writers()?;
    if older.is_empty() {
        register_self()?;
        // An open gate is re-inspected at most every two seconds; a closed
        // one is never cached.
        // Profile evidence is live filesystem evidence and must be rechecked
        // on every gate invocation, rather than receiving the no-peer cache.
        if cacheable
            && !excluded_profile
            && let Ok(mut guard) = OPEN_UNTIL.lock()
        {
            *guard = Some(now + std::time::Duration::from_secs(2));
        }
        return Ok(());
    }
    for writer in &older {
        if let Err(blocked) = profile::separate(&root, writer.pid) {
            log::warn!(
                "EmuWiz with PID {} is not shown to be separate: {}",
                writer.pid,
                blocked.reason()
            );
        }
    }
    let list = older
        .iter()
        .map(|writer| format!("{} (PID {})", writer.executable.display(), writer.pid))
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "{OLDER_WRITER_RUNNING}: {list}. It could rewrite Undo records while they are being \
         saved, so organising, renaming and Undo are disabled here until it is closed. Nothing was \
         changed"
    ))
}

/// Whether an error is the older-writer refusal.
pub fn is_older_writer_refusal(error: &str) -> bool {
    error.contains(OLDER_WRITER_RUNNING) || error.contains(HIDDEN_WRITER_RUNNING)
}

/// Whether an error is this gate refusing for any reason that may pass by
/// itself: another EmuWiz, or a process that could not be inspected. Nothing
/// was written then.
pub fn is_gate_refusal(error: &str) -> bool {
    is_older_writer_refusal(error)
        || (error.contains(CANNOT_INSPECT) && error.contains("Nothing was changed"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fake process table with one process of the given executable name.
    pub(crate) fn fake_table(name: &str, pid: u32, started: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        add_process(root.path(), name, pid, started);
        root
    }

    /// Adds a process whose executable is a real file inside the table.
    pub(crate) fn add_process(root: &Path, name: &str, pid: u32, started: &str) {
        let process = root.join(pid.to_string());
        std::fs::create_dir_all(&process).unwrap();
        let binary = root.join("bin").join(format!("{pid}")).join(name);
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, b"binary").unwrap();
        std::os::unix::fs::symlink(&binary, process.join("exe")).unwrap();
        std::fs::write(
            process.join("stat"),
            format!("{pid} ({name}) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {started} 0 0"),
        )
        .unwrap();
    }

    #[test]
    fn genuinely_isolated_profiles_do_not_block_journal_work() {
        let table = fake_table("emuwiz-gui", 4_800_001, "81");
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        let peer = tempfile::tempdir().unwrap();
        for tail in [".config/emuwiz", ".local/share/emuwiz"] {
            std::fs::create_dir_all(peer.path().join(tail)).unwrap();
        }
        let ours = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ours.path().join(".local/share/emuwiz")).unwrap();
        std::fs::create_dir_all(ours.path().join(".config/emuwiz")).unwrap();
        let process = table.path().join("4800001");
        std::fs::write(
            process.join("environ"),
            format!("HOME={}\0", peer.path().display()),
        )
        .unwrap();
        std::fs::write(process.join("cmdline"), b"emuwiz-gui\0").unwrap();
        std::fs::create_dir(process.join("fd")).unwrap();
        std::os::unix::fs::symlink(peer.path(), process.join("cwd")).unwrap();
        std::fs::create_dir(process.join("ns")).unwrap();
        std::os::unix::fs::symlink(
            std::fs::read_link("/proc/self/ns/mnt").unwrap(),
            process.join("ns/mnt"),
        )
        .unwrap();
        std::os::unix::fs::symlink("/", process.join("root")).unwrap();
        let own = std::process::id();
        add_process(table.path(), "emuwiz-gui", own, "82");
        std::fs::write(
            table.path().join(own.to_string()).join("environ"),
            format!("HOME={}\0", ours.path().display()),
        )
        .unwrap();
        std::fs::write(
            table.path().join(own.to_string()).join("cmdline"),
            b"emuwiz-gui\0",
        )
        .unwrap();
        assert!(
            older_writers().is_empty(),
            "isolated profile must not close the gate"
        );
        assert!(finalise_incompatible_writers().is_empty());
        assert!(
            try_older_writers().unwrap().1,
            "profile exception must disable caching"
        );
        assert!(check().is_ok());
        assert!(check_finalise().is_ok());
        // The next check must re-evaluate newly shared journal aliases.
        std::os::unix::fs::symlink(
            ours.path().join(".local/share/emuwiz"),
            peer.path().join(".local/share/emuwiz/shared-journals"),
        )
        .unwrap();
        assert!(check().is_err());
    }

    /// A separate copy whose evidence does not hold still at first is read
    /// again; one that never settles closes the gate, and so does a real
    /// conflict, which is never read again in the hope of a better answer.
    #[test]
    fn evidence_that_does_not_hold_still_is_read_again_within_a_bound() {
        use std::time::{Duration, Instant};
        let table = fake_table("emuwiz-gui", 4_800_009, "81");
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        let (peer, ours) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for home in [peer.path(), ours.path()] {
            for tail in [".config/emuwiz", ".local/share/emuwiz"] {
                std::fs::create_dir_all(home.join(tail)).unwrap();
            }
        }
        profile::tests::configure_process(table.path(), 4_800_009, peer.path());
        let own = table.path().join(std::process::id().to_string());
        add_process(table.path(), "emuwiz-gui", std::process::id(), "82");
        let home = format!("HOME={}\0", ours.path().display());
        std::fs::write(own.join("environ"), home).unwrap();
        std::fs::write(own.join("cmdline"), b"emuwiz-gui\0").unwrap();
        check().unwrap();

        // Two names for one file, as in the middle of a safe replace.
        let data = peer.path().join(".local/share/emuwiz");
        std::fs::write(data.join("record.new"), b"record").unwrap();
        std::fs::hard_link(data.join("record.new"), data.join("record")).unwrap();
        let settle = {
            let staging = data.join("record.new");
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(60));
                std::fs::remove_file(staging).unwrap();
            })
        };
        check().expect("read again until it held still");
        settle.join().unwrap();

        std::fs::hard_link(data.join("record"), data.join("record.new")).unwrap();
        let started = Instant::now();
        assert!(is_older_writer_refusal(&check().unwrap_err()));
        assert!(started.elapsed() >= SETTLE_BOUND);
        assert!(started.elapsed() < SETTLE_BOUND * 10);
        std::fs::remove_file(data.join("record.new")).unwrap();
        check().unwrap();

        let journal = ours.path().join(".local/share/emuwiz/journal");
        std::fs::write(&journal, b"journal").unwrap();
        std::os::unix::fs::symlink(&journal, table.path().join("4800009/fd/3")).unwrap();
        let started = Instant::now();
        assert!(is_older_writer_refusal(&check().unwrap_err()));
        assert!(
            started.elapsed() < SETTLE_BOUND,
            "a conflict answers at once"
        );
        std::fs::remove_file(table.path().join("4800009/fd/3")).unwrap();
        check().unwrap();

        // A second, unregistered EmuWiz on the very same profile.
        std::fs::write(
            table.path().join("4800009/environ"),
            format!("HOME={}\0", ours.path().display()),
        )
        .unwrap();
        let started = Instant::now();
        assert!(is_older_writer_refusal(&check().unwrap_err()));
        assert!(
            started.elapsed() < SETTLE_BOUND,
            "the same profile refuses at once"
        );
    }

    #[test]
    fn unreadable_live_executable_is_unknown_but_confirmed_exit_and_zombie_are_safe() {
        let table = fake_table("emuwiz-gui", 4_800_003, "84");
        let process = table.path().join("4800003");
        std::fs::remove_file(process.join("exe")).unwrap();
        assert!(candidate_executable(&process).is_err());
        std::fs::write(process.join("exe"), b"not a readable executable link").unwrap();
        assert!(candidate_executable(&process).is_err());
        std::fs::write(process.join("stat"), "4800003 (emuwiz-gui) Z 1 1").unwrap();
        assert!(candidate_executable(&process).unwrap().is_none());
        std::fs::remove_dir_all(&process).unwrap();
        assert!(candidate_executable(&process).unwrap().is_none());
    }

    /// A process caught mid-exit (program already given up, not yet a zombie,
    /// not yet gone) is waited for, not refused at once: on a busy machine
    /// some short-lived program is always exiting, and that refused real
    /// journal work (link-repair rehearsal 2026-12-05, twice). One that
    /// never finishes exiting still refuses (the test above).
    #[test]
    fn a_process_caught_while_exiting_is_waited_for_and_then_safe() {
        for becomes_zombie in [true, false] {
            let table = fake_table("sleep", 4_800_004, "84");
            let process = table.path().join("4800004");
            std::fs::remove_file(process.join("exe")).unwrap();
            let finishing = process.clone();
            let exit = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(60));
                if becomes_zombie {
                    std::fs::write(finishing.join("stat"), "4800004 (sleep) Z 1 1").unwrap();
                } else {
                    std::fs::remove_dir_all(&finishing).unwrap();
                }
            });
            assert!(candidate_executable(&process).unwrap().is_none());
            exit.join().unwrap();
        }
    }

    /// Adds a process whose `exe` the kernel hides (PermissionDenied).
    /// `cmdline: None` leaves it unreadable (absent).
    fn add_hidden(
        root: &Path,
        pid: u32,
        ppid: u32,
        comm: &str,
        cmdline: Option<&[u8]>,
        status: &str,
    ) -> PathBuf {
        let process = root.join(pid.to_string());
        std::fs::create_dir_all(&process).unwrap();
        std::fs::write(process.join("comm"), format!("{comm}\n")).unwrap();
        if let Some(cmdline) = cmdline {
            std::fs::write(process.join("cmdline"), cmdline).unwrap();
        }
        std::fs::write(
            process.join("stat"),
            format!("{pid} ({comm}) S {ppid} 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 90 0 0"),
        )
        .unwrap();
        std::fs::write(process.join("status"), status).unwrap();
        hide_executable_for_this_thread(Some(process.clone()));
        process
    }

    const PLAIN: &str =
        "Uid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\nCapPrm:\t0000000000000000\n";

    /// The gate's verdict on a table, through the real `check()`.
    fn gate(root: &Path) -> Result<(), String> {
        set_process_root_for_this_thread(Some(root.to_path_buf()));
        check()
    }

    #[test]
    fn hidden_system_programs_with_kernel_evidence_are_skipped_and_the_gate_opens() {
        let _reset = Reset;
        let table = tempfile::tempdir().unwrap();
        let root = table.path();
        let manager = add_hidden(
            root,
            4_900_001,
            1,
            "systemd",
            Some(b"/usr/lib/systemd/systemd\0--user\0"),
            PLAIN,
        );
        add_hidden(
            root,
            4_900_002,
            4_900_001,
            "(sd-pam)",
            Some(b"(sd-pam)\0"),
            PLAIN,
        );
        add_hidden(
            root,
            4_900_008,
            4_900_001,
            "gpg-agent",
            Some(b"/usr/bin/gpg-agent\0--supervised\0"),
            PLAIN,
        );
        add_hidden(
            root,
            4_900_003,
            4_900_001,
            "sunshine",
            Some(b"/usr/bin/sunshine\0"),
            "Gid:\t1000\t1000\t1000\t1000\nCapPrm:\t0000000000800000\n",
        );
        add_hidden(
            root,
            4_900_004,
            1,
            "ssh-agent",
            Some(b"ssh-agent\0-s\0"),
            "Gid:\t1000\t1000\t111\t1000\nCapPrm:\t0000000000000000\n",
        );
        // A root-owned sshd parent cannot be faked as another user; this
        // test runner's table entry is owned by whoever runs it.
        add_process(root, "sshd", 4_900_005, "1");
        std::fs::write(root.join("4900005/comm"), "sshd\n").unwrap();
        add_hidden(
            root,
            4_900_006,
            4_900_005,
            "sshd",
            Some(b"sshd: me@pts/0\0\0\0"),
            PLAIN,
        );
        add_hidden(
            root,
            4_900_007,
            4_900_006,
            "sftp-server",
            Some(b"/usr/lib/openssh/sftp-server\0"),
            PLAIN,
        );

        assert!(candidate_executable(&manager).unwrap().is_none());
        for pid in [4_900_002, 4_900_003, 4_900_004, 4_900_007, 4_900_008] {
            assert!(
                candidate_executable(&root.join(pid.to_string()))
                    .unwrap()
                    .is_none(),
                "{pid}"
            );
        }
        // Listed or not, a hidden process that does not mention EmuWiz is
        // passed over; the kernel evidence only names why it is hidden.
        assert!(
            candidate_executable(&root.join("4900006"))
                .unwrap()
                .is_none()
        );
        gate(root).unwrap();
    }

    #[test]
    fn gpg_agent_is_skipped_only_as_the_user_manager_starts_it() {
        let _reset = Reset;
        let cases: &[(u32, &str, &[u8])] = &[
            (4_900_041, "gpg-agent", b"gpg-agent\0--daemon\0"),
            (4_900_041, "gpg-agent", b"/usr/bin/gpg-agent\0"),
            (
                4_900_041,
                "gpg-agent",
                b"/usr/bin/gpg-agent\0--supervised\0--homedir\0/x\0",
            ),
            (
                4_900_041,
                "gpg-agent",
                b"/opt/emuwiz/gpg-agent\0--supervised\0",
            ),
            (
                4_900_041,
                "emuwiz-v2",
                b"/usr/bin/gpg-agent\0--supervised\0",
            ),
            (
                4_900_041,
                "gpg-agent",
                b"/home/me/My Apps/emuwiz-v2\0--supervised\0",
            ),
            // A parent that only looks like the user manager.
            (
                4_900_042,
                "gpg-agent",
                b"/usr/bin/gpg-agent\0--supervised\0",
            ),
            (
                4_900_043,
                "gpg-agent",
                b"/usr/bin/gpg-agent\0--supervised\0",
            ),
        ];
        for (ppid, comm, cmdline) in cases {
            let table = tempfile::tempdir().unwrap();
            let root = table.path();
            add_hidden(
                root,
                4_900_041,
                1,
                "systemd",
                Some(b"/usr/lib/systemd/systemd\0--user\0"),
                PLAIN,
            );
            add_hidden(
                root,
                4_900_042,
                4_242,
                "systemd",
                Some(b"/usr/lib/systemd/systemd\0--user\0"),
                PLAIN,
            );
            add_hidden(
                root,
                4_900_043,
                1,
                "systemd",
                Some(b"/usr/lib/systemd/systemd\0--system\0"),
                PLAIN,
            );
            let agent = add_hidden(root, 4_900_049, *ppid, comm, Some(cmdline), PLAIN);
            let first = String::from_utf8_lossy(cmdline);
            let first = first.split('\0').next().unwrap_or_default();
            let base = Path::new(first).file_name().unwrap().to_string_lossy();
            if comm.starts_with("emuwiz") || base.starts_with("emuwiz") {
                let refusal = candidate_executable(&agent).unwrap_err();
                assert!(refusal.contains(&format!("{comm:?}")), "{refusal}");
                assert!(gate(root).is_err(), "{ppid} {comm} {cmdline:?}");
            } else {
                assert!(candidate_executable(&agent).unwrap().is_none());
                gate(root).unwrap();
            }
            hide_executable_for_this_thread(None);
        }
        let table = tempfile::tempdir().unwrap();
        let root = table.path();
        add_hidden(
            root,
            4_900_041,
            1,
            "systemd",
            Some(b"/usr/lib/systemd/systemd\0--user\0"),
            PLAIN,
        );
        let agent = add_hidden(
            root,
            4_900_049,
            4_900_041,
            "gpg-agent",
            Some(b"/usr/bin/gpg-agent\0--supervised\0"),
            PLAIN,
        );
        assert!(candidate_executable(&agent).unwrap().is_none());
        gate(root).unwrap();
    }

    #[test]
    fn a_hidden_process_with_no_usable_command_line_refuses() {
        let _reset = Reset;
        for cmdline in [
            None,
            Some(&b""[..]),
            Some(&b"\0"[..]),
            Some(&b"\xff\xfe\0"[..]),
        ] {
            let table = tempfile::tempdir().unwrap();
            let process = add_hidden(table.path(), 4_900_011, 1, "systemd", cmdline, PLAIN);
            let refusal = candidate_executable(&process).unwrap_err();
            assert!(
                refusal.contains("cannot inspect running process"),
                "{refusal}"
            );
            assert!(refusal.contains("\"systemd\""), "{refusal}");
            assert!(gate(table.path()).is_err(), "{cmdline:?}");
            hide_executable_for_this_thread(None);
        }
    }

    #[test]
    fn a_hidden_emuwiz_refuses_however_it_was_started() {
        let _reset = Reset;
        let cases: &[(&str, &[u8])] = &[
            ("emuwiz-v2", b"/opt/x/emuwiz-v2\0"),
            ("emuwiz-v2", b"/home/me/My Apps/emuwiz-v2\0--library\0x\0"),
            ("sh", b"/bin/sh\0/x/emuwiz-launch.sh\0--go\0"),
            ("archivefs-gui", b"/x/archivefs-gui\0"),
            ("archivefs-cli", b"archivefs-cli\0scan\0"),
            // A familiar name cannot hide a program that is named EmuWiz.
            ("emuwiz", b"/usr/lib/systemd/systemd\0--user\0"),
            ("systemd", b"/home/me/My Apps/emuwiz-v2\0--user\0"),
        ];
        for (comm, cmdline) in cases {
            let table = tempfile::tempdir().unwrap();
            let process = add_hidden(table.path(), 4_900_021, 1, comm, Some(cmdline), PLAIN);
            let refusal = candidate_executable(&process).unwrap_err();
            assert!(refusal.contains(&format!("{comm:?}")), "{refusal}");
            assert!(gate(table.path()).is_err(), "{comm} {cmdline:?}");
            hide_executable_for_this_thread(None);
        }
        // The full path with spaces is what the refusal names.
        let table = tempfile::tempdir().unwrap();
        let process = add_hidden(
            table.path(),
            4_900_022,
            1,
            "emuwiz-v2",
            Some(b"/home/me/My Apps/emuwiz-v2\0"),
            PLAIN,
        );
        let refusal = candidate_executable(&process).unwrap_err();
        assert!(
            refusal.contains("started as \"/home/me/My Apps/emuwiz-v2\""),
            "{refusal}"
        );
    }

    /// A normal desktop has many other same-user programs that hide `exe`
    /// (set-id, capability-bearing or self-protecting). None mentions EmuWiz,
    /// so none may close the gate, listed or not, with or without their
    /// kernel evidence.
    #[test]
    fn a_hidden_program_that_does_not_mention_emuwiz_does_not_block() {
        let _reset = Reset;
        let cases: &[(u32, &str, &[u8], &str)] = &[
            (1, "some-daemon", b"/usr/bin/some-daemon\0", PLAIN),
            (
                1,
                "xinit",
                b"xinit\0/etc/X11/xinit/xinitrc\0--\0:1\0",
                PLAIN,
            ),
            (1, "flatpak-portal", b"/usr/libexec/flatpak-portal\0", PLAIN),
            (4_242, "steam", b"/usr/lib/steam/steam\0-silent\0", PLAIN),
            (
                4_242,
                "gpg-agent",
                b"/usr/bin/gpg-agent\0--supervised\0",
                PLAIN,
            ),
            (
                1,
                "systemd",
                b"/usr/lib/systemd/systemd\0--user\0--x\0",
                PLAIN,
            ),
            (1, "sunshine", b"/usr/bin/sunshine\0", PLAIN),
            (1, "sshd", b"sshd: me@pts/0\0", PLAIN),
            (1, "systemd", b"/usr/bin/other\0--user\0", PLAIN),
        ];
        for (ppid, comm, cmdline, status) in cases {
            let table = tempfile::tempdir().unwrap();
            let process = add_hidden(table.path(), 4_900_031, *ppid, comm, Some(cmdline), status);
            assert!(
                candidate_executable(&process).unwrap().is_none(),
                "{comm} {cmdline:?}"
            );
            gate(table.path()).unwrap_or_else(|e| panic!("{comm}: {e}"));
            hide_executable_for_this_thread(None);
        }
    }

    /// The refusal for a hidden process that looks like EmuWiz names the
    /// copy and says what to do, in plain words.
    #[test]
    fn a_hidden_emuwiz_like_process_refuses_with_an_actionable_message() {
        let _reset = Reset;
        let table = tempfile::tempdir().unwrap();
        add_hidden(
            table.path(),
            4_900_061,
            1,
            "emuwiz-gui",
            Some(b"/tmp/.mount_x/emuwiz-gui\0--open\0/home/me/library\0"),
            PLAIN,
        );
        let refusal = gate(table.path()).unwrap_err();
        assert!(refusal.starts_with(HIDDEN_WRITER_RUNNING), "{refusal}");
        assert!(refusal.contains("PID 4900061"), "{refusal}");
        assert!(refusal.contains("Close that EmuWiz"), "{refusal}");
        assert!(refusal.contains("try again"), "{refusal}");
        assert!(!refusal.contains("cannot inspect"), "{refusal}");
        assert!(is_older_writer_refusal(&refusal));
    }

    /// A source checkout with `scripts/<name>` as a Python script, for the
    /// build-housekeeping tests.
    fn checkout_with_script(name: &str, content: &[u8], mode: u32) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let checkout = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(checkout.path().join(".git")).unwrap();
        let scripts = checkout.path().join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        // Independent of the umask of whoever runs the tests: the checkout
        // folder follows it too (0775 under a 0002 umask, as on GitLab's
        // runner), and a group-writable checkout is only passed over when the
        // group is proven private, which these fixtures do not write files for.
        for directory in [checkout.path(), scripts.as_path()] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let script = scripts.join(name);
        std::fs::write(&script, content).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(mode)).unwrap();
        checkout
    }

    const PYTHON_SCRIPT: &[u8] = b"#!/usr/bin/env python3\nprint('x')\n";

    /// Adds a hidden process running with `cwd` as its working directory.
    fn add_hidden_in(root: &Path, pid: u32, comm: &str, cmdline: &[u8], cwd: Option<&Path>) {
        let process = add_hidden(root, pid, 1, comm, Some(cmdline), PLAIN);
        if let Some(cwd) = cwd {
            std::os::unix::fs::symlink(cwd, process.join("cwd")).unwrap();
        }
    }

    /// Writes the fake group and passwd files of a test process table: this
    /// user with their own group, `group_members` listed in that group, and
    /// `other_passwd` extra account lines.
    fn write_accounts(root: &Path, group_members: &str, other_passwd: &str) {
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        std::fs::write(
            root.join(".etc-passwd"),
            format!("me:x:{uid}:{gid}::/home/me:/bin/bash\n{other_passwd}"),
        )
        .unwrap();
        std::fs::write(
            root.join(".etc-group"),
            format!("me:x:{gid}:{group_members}\n"),
        )
        .unwrap();
    }

    /// The owner's machine has umask 0002: the helper, `scripts/` and the
    /// checkout are 0775 and group-owned by the user's own private group.
    /// That must still be passed over, but a shared group, a listed member or
    /// an unprovable group must not.
    #[test]
    fn a_group_writable_checkout_of_a_private_group_still_qualifies() {
        use std::os::unix::fs::PermissionsExt;
        let _reset = Reset;
        let checkout = checkout_with_script("emuwiz-cargo-retention", PYTHON_SCRIPT, 0o775);
        for directory in [
            checkout.path().join("scripts"),
            checkout.path().to_path_buf(),
        ] {
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o775)).unwrap();
        }
        let absolute = format!(
            "{}/scripts/emuwiz-cargo-retention",
            checkout.path().display()
        );
        let line = format!("/usr/bin/python3\0-I\0{absolute}\0run\0");
        let verdict = |accounts: Option<(&str, &str)>| {
            let table = tempfile::tempdir().unwrap();
            if let Some((members, other)) = accounts {
                write_accounts(table.path(), members, other);
            }
            add_hidden_in(table.path(), 4_900_086, "python3", line.as_bytes(), None);
            let result = gate(table.path());
            hide_executable_for_this_thread(None);
            result
        };
        verdict(Some(("", ""))).expect("private group");
        verdict(Some(("me", ""))).expect("private group listing only the user");
        assert!(verdict(Some(("someone", ""))).is_err(), "another member");
        let gid = unsafe { libc::getegid() };
        assert!(
            verdict(Some(("", &format!("other:x:4242:{gid}::/h:/bin/sh\n")))).is_err(),
            "another account has it as primary group"
        );
        assert!(verdict(None).is_err(), "group files unreadable");
        // World-writable never qualifies, whatever the group.
        std::fs::set_permissions(
            checkout.path().join("scripts"),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        assert!(verdict(Some(("", ""))).is_err(), "world-writable folder");
    }

    /// `emuwiz-cargo-maintain` is started by cargo-iso the same way.
    #[test]
    fn the_cargo_maintain_helper_is_passed_over_like_the_retention_helper() {
        let _reset = Reset;
        let checkout = checkout_with_script("emuwiz-cargo-maintain", PYTHON_SCRIPT, 0o755);
        let absolute = format!(
            "{}/scripts/emuwiz-cargo-maintain",
            checkout.path().display()
        );
        let table = tempfile::tempdir().unwrap();
        add_hidden_in(
            table.path(),
            4_900_087,
            "python3",
            format!("python3\0-I\0{absolute}\0admit\0--target\0/x\0").as_bytes(),
            None,
        );
        gate(table.path()).unwrap();
    }

    /// Regression: `python3 -I scripts/emuwiz-cargo-retention run ...`, started
    /// by `scripts/cargo-iso` after a build, was taken for another EmuWiz
    /// whenever its `exe` was unreadable, and closed Organise, Rename and Undo
    /// for as long as it ran. The script is a build helper, not a writer.
    #[test]
    fn a_hidden_build_housekeeping_script_does_not_block() {
        let _reset = Reset;
        let checkout = checkout_with_script("emuwiz-cargo-retention", PYTHON_SCRIPT, 0o755);
        let absolute = format!(
            "{}/scripts/emuwiz-cargo-retention",
            checkout.path().display()
        );
        let cases: Vec<(&str, Vec<u8>)> = vec![
            (
                "python3",
                b"python3\0-I\0scripts/emuwiz-cargo-retention\0run\0--target\0/x/y\0".to_vec(),
            ),
            (
                "python3",
                format!("/usr/bin/python3\0-I\0{absolute}\0run\0").into_bytes(),
            ),
            // Started through its `#!` line: the kernel names it after the script.
            (
                "emuwiz-cargo-re",
                b"/usr/bin/python3\0-I\0scripts/emuwiz-cargo-retention\0run\0".to_vec(),
            ),
        ];
        for (comm, cmdline) in &cases {
            let table = tempfile::tempdir().unwrap();
            add_hidden_in(
                table.path(),
                4_900_081,
                comm,
                cmdline,
                Some(checkout.path()),
            );
            gate(table.path()).unwrap_or_else(|e| panic!("{comm} {cmdline:?}: {e}"));
            hide_executable_for_this_thread(None);
        }
        // The real incident: a non-dumpable helper hides `exe` AND `cwd`
        // (comm and cmdline stay readable). `scripts/cargo-iso` starts the
        // helper by absolute path, so the path in argv is the evidence.
        for comm in ["python3", "emuwiz-cargo-re"] {
            let table = tempfile::tempdir().unwrap();
            add_hidden_in(
                table.path(),
                4_900_083,
                comm,
                format!("/usr/bin/python3\0-I\0{absolute}\0run\0--target\0/x\0").as_bytes(),
                None,
            );
            gate(table.path()).unwrap_or_else(|e| panic!("{comm}: {e}"));
            hide_executable_for_this_thread(None);
        }
        // Plain mode flags before the script are fine.
        let table = tempfile::tempdir().unwrap();
        add_hidden_in(
            table.path(),
            4_900_084,
            "python3",
            format!("python3\0-I\0-B\0{absolute}\0run\0").as_bytes(),
            None,
        );
        gate(table.path()).unwrap();
        hide_executable_for_this_thread(None);
        let table = tempfile::tempdir().unwrap();
        add_hidden_in(
            table.path(),
            4_900_085,
            "python3",
            format!("python3\0-IB\0{absolute}\0run\0").as_bytes(),
            None,
        );
        gate(table.path()).unwrap();
        hide_executable_for_this_thread(None);
        // Scripts of other tools in a folder named emuwiz never counted.
        let table = tempfile::tempdir().unwrap();
        add_hidden_in(
            table.path(),
            4_900_082,
            "python3",
            b"/usr/bin/python3\0-I\0/home/me/emuwiz/scripts/cleanup.py\0",
            None,
        );
        gate(table.path()).unwrap();
    }

    /// The housekeeping exemption is positive evidence, never a name: every
    /// lookalike that the file system does not vouch for still refuses.
    #[test]
    fn lookalikes_of_the_housekeeping_script_still_refuse() {
        let _reset = Reset;
        let good = checkout_with_script("emuwiz-cargo-retention", PYTHON_SCRIPT, 0o755);
        let cmd = b"python3\0-I\0scripts/emuwiz-cargo-retention\0run\0".to_vec();
        let refuses = |label: &str, comm: &str, cmdline: &[u8], cwd: Option<&Path>| {
            let table = tempfile::tempdir().unwrap();
            add_hidden_in(table.path(), 4_900_091, comm, cmdline, cwd);
            let refusal = gate(table.path()).expect_err(label);
            assert!(
                refusal.starts_with(HIDDEN_WRITER_RUNNING),
                "{label}: {refusal}"
            );
            assert!(refusal.contains("PID 4900091"), "{label}: {refusal}");
            hide_executable_for_this_thread(None);
        };
        // Working directory unreadable: a relative script cannot be located.
        refuses("no cwd", "python3", &cmd, None);
        // Script not where the process says (wrong directory, nothing there).
        let empty = tempfile::tempdir().unwrap();
        refuses("script missing", "python3", &cmd, Some(empty.path()));
        // Not in a source checkout (no .git beside scripts/).
        let no_git = checkout_with_script("emuwiz-cargo-retention", PYTHON_SCRIPT, 0o755);
        std::fs::remove_dir(no_git.path().join(".git")).unwrap();
        refuses("no checkout", "python3", &cmd, Some(no_git.path()));
        // Writable by others.
        let open = checkout_with_script("emuwiz-cargo-retention", PYTHON_SCRIPT, 0o777);
        refuses("world-writable", "python3", &cmd, Some(open.path()));
        // A binary or shell wrapper renamed to the same name.
        let elf = checkout_with_script("emuwiz-cargo-retention", b"\x7fELF....", 0o755);
        refuses("binary", "python3", &cmd, Some(elf.path()));
        let shell = checkout_with_script(
            "emuwiz-cargo-retention",
            b"#!/bin/sh\nexec emuwiz-gui\n",
            0o755,
        );
        refuses("shell wrapper", "python3", &cmd, Some(shell.path()));
        // Another EmuWiz-named script, even in the same place.
        let other = checkout_with_script("emuwiz-launch.py", PYTHON_SCRIPT, 0o755);
        refuses(
            "other script",
            "python3",
            b"python3\0scripts/emuwiz-launch.py\0",
            Some(other.path()),
        );
        // Not a Python interpreter, or not named like the script or an interpreter.
        refuses(
            "shell interpreter",
            "sh",
            b"/bin/sh\0scripts/emuwiz-cargo-retention\0",
            Some(good.path()),
        );
        refuses("odd comm", "emuwiz-gui", &cmd, Some(good.path()));
        // An absolute path to a script that is not in a checkout.
        refuses(
            "absolute elsewhere",
            "python3",
            b"python3\0/tmp/emuwiz-cargo-retention\0",
            None,
        );
        // The same helper by RELATIVE path with its working directory also
        // hidden cannot be located, so it refuses (`no cwd` above); an option
        // that runs other code before the script means the script is not the
        // program.
        for line in [
            &b"python3\0-c\0emuwiz-cargo-retention\0run\0"[..],
            &b"python3\0-m\0emuwiz-cargo-retention\0run\0"[..],
            &b"python3\0-W\0emuwiz-cargo-retention\0run\0"[..],
            &b"python3\0-X\0emuwiz-cargo-retention\0run\0"[..],
            &b"python3\0-\0scripts/emuwiz-cargo-retention\0run\0"[..],
            &b"python3\0-Ic\0emuwiz-cargo-retention\0run\0"[..],
            &b"python3\0-I\0-c\0scripts/emuwiz-cargo-retention\0run\0"[..],
        ] {
            refuses("option before script", "python3", line, Some(good.path()));
        }
        // A folder or checkout others can write to, or a loose shebang.
        {
            use std::os::unix::fs::PermissionsExt;
            let loose = checkout_with_script("emuwiz-cargo-retention", PYTHON_SCRIPT, 0o755);
            std::fs::set_permissions(
                loose.path().join("scripts"),
                std::fs::Permissions::from_mode(0o775),
            )
            .unwrap();
            refuses(
                "group-writable scripts folder",
                "python3",
                &cmd,
                Some(loose.path()),
            );
            let loose = checkout_with_script("emuwiz-cargo-retention", PYTHON_SCRIPT, 0o755);
            std::fs::set_permissions(loose.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
            refuses(
                "world-writable checkout",
                "python3",
                &cmd,
                Some(loose.path()),
            );
        }
        for shebang in [
            &b"#!/bin/sh # python\nx\n"[..],
            &b"#!/usr/bin/env sh python3\n"[..],
            &b"#!/opt/emuwiz/emuwiz-gui\n"[..],
            &b"# python\n"[..],
            &b"#!/usr/bin/env -S bash -c python3\n"[..],
        ] {
            let loose = checkout_with_script("emuwiz-cargo-retention", shebang, 0o755);
            refuses("shebang", "python3", &cmd, Some(loose.path()));
        }
        // Symlink to a differently named file.
        let linked = checkout_with_script("other-tool", PYTHON_SCRIPT, 0o755);
        std::os::unix::fs::symlink(
            linked.path().join("scripts/other-tool"),
            linked.path().join("scripts/emuwiz-cargo-retention"),
        )
        .unwrap();
        refuses(
            "symlink to other name",
            "python3",
            &cmd,
            Some(linked.path()),
        );
    }

    const INSTALLED_MAINTAIN: &str =
        "/usr/local/libexec/emuwiz-cargo-maintain/emuwiz-cargo-maintain";
    /// How the system service starts it.
    const MAINTAIN_LINE: &[u8] = b"/usr/bin/python3\0-I\0-S\0/usr/local/libexec/emuwiz-cargo-maintain/emuwiz-cargo-maintain\0--as-user\0me\0run\0";
    /// Root started it; it works as this user.
    const LENT_BY_ROOT: &str =
        "Uid:\t0\t1000\t0\t1000\nGid:\t1000\t1000\t1000\t1000\nCapPrm:\t00000000000800c4\n";

    /// A model of the system's files with the maintenance installed, used by
    /// this thread until `Reset` drops.
    fn installed_maintenance(content: &[u8]) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let system = tempfile::tempdir().unwrap();
        let script = system.path().join(&INSTALLED_MAINTAIN[1..]);
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, content).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
        for folder in script.ancestors().skip(1) {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755)).unwrap();
            if folder == system.path() {
                break;
            }
        }
        system_files(system.path(), unsafe { libc::geteuid() });
        system
    }

    fn system_files(root: &Path, owner: u32) {
        SYSTEM_FILES.with(|cell| *cell.borrow_mut() = Some((root.to_path_buf(), owner)));
    }

    /// Regression: the build-cache maintenance a system service runs every few
    /// minutes was taken for another EmuWiz, so a rename or Undo was refused, or
    /// stopped part way, whenever one of its runs came along.
    #[test]
    fn the_installed_cargo_maintenance_service_closes_neither_gate() {
        let _reset = Reset;
        let _system = installed_maintenance(PYTHON_SCRIPT);
        let table = tempfile::tempdir().unwrap();
        // Two services on two caches, and a child one of them has just forked:
        // it has given root up but not yet started its own program.
        for pid in [4_900_201, 4_900_202] {
            add_hidden(
                table.path(),
                pid,
                1,
                "python3",
                Some(MAINTAIN_LINE),
                LENT_BY_ROOT,
            );
        }
        add_hidden(
            table.path(),
            4_900_203,
            4_900_202,
            "python3",
            Some(MAINTAIN_LINE),
            PLAIN,
        );
        gate(table.path()).unwrap();
        assert_eq!(try_finalise_incompatible_writers().unwrap(), Vec::new());

        // It vouches for itself only: an older EmuWiz beside it still refuses.
        add_process(table.path(), "emuwiz-gui", 4_900_204, "77");
        let refusal = gate(table.path()).unwrap_err();
        assert!(refusal.contains("4900204"), "{refusal}");
        assert!(!refusal.contains("4900201"), "{refusal}");
    }

    /// Without every piece of evidence the installed path is only a name.
    #[test]
    fn lookalikes_of_the_installed_cargo_maintenance_still_refuse() {
        use std::os::unix::fs::PermissionsExt;
        let _reset = Reset;
        let refuses = |label: &str, comm: &str, line: &[u8], status: &str| {
            let table = tempfile::tempdir().unwrap();
            add_hidden(table.path(), 4_900_211, 1, comm, Some(line), status);
            let refusal = gate(table.path()).expect_err(label);
            assert!(
                refusal.starts_with(HIDDEN_WRITER_RUNNING) && refusal.contains("PID 4900211"),
                "{label}: {refusal}"
            );
            hide_executable_for_this_thread(None);
        };
        let system = installed_maintenance(PYTHON_SCRIPT);
        let me = unsafe { libc::geteuid() };

        // Not started by root, or only half of the evidence for it.
        refuses("own process", "python3", MAINTAIN_LINE, PLAIN);
        refuses("no status", "python3", MAINTAIN_LINE, "");
        for ids in ["0\t1000\t1000\t1000", "1000\t1000\t0\t1000"] {
            refuses("half", "python3", MAINTAIN_LINE, &format!("Uid:\t{ids}\n"));
        }
        // A child of the service that runs something else.
        {
            let table = tempfile::tempdir().unwrap();
            add_hidden(
                table.path(),
                4_900_212,
                1,
                "python3",
                Some(MAINTAIN_LINE),
                LENT_BY_ROOT,
            );
            add_hidden(
                table.path(),
                4_900_213,
                4_900_212,
                "emuwiz-gui",
                Some(b"/opt/emuwiz-gui\0"),
                PLAIN,
            );
            let refusal = gate(table.path()).unwrap_err();
            assert!(refusal.contains("PID 4900213"), "{refusal}");
            hide_executable_for_this_thread(None);
        }
        // Another program, script, place or way of starting, lent by root too.
        let folder = "/usr/local/libexec/emuwiz-cargo-maintain";
        for (label, comm, line) in [
            ("gui", "emuwiz-gui", "/usr/bin/emuwiz-gui\0".to_owned()),
            (
                "odd comm",
                "emuwiz-gui",
                String::from_utf8(MAINTAIN_LINE.to_vec()).unwrap(),
            ),
            (
                "shell",
                "sh",
                format!("/bin/sh\0{INSTALLED_MAINTAIN}\0run\0"),
            ),
            (
                "other script",
                "python3",
                format!("python3\0-I\0{folder}/emuwiz-launch.py\0"),
            ),
            (
                "other place",
                "python3",
                "python3\0-I\0/opt/emuwiz-cargo-maintain\0run\0".to_owned(),
            ),
            (
                "indirect path",
                "python3",
                format!("python3\0-I\0{folder}/../emuwiz-cargo-maintain/emuwiz-cargo-maintain\0"),
            ),
            (
                "code before the script",
                "python3",
                format!("python3\0-c\0{INSTALLED_MAINTAIN}\0run\0"),
            ),
            (
                "not installed",
                "python3",
                format!("python3\0-I\0{folder}/emuwiz-cargo-retire\0run\0"),
            ),
        ] {
            refuses(label, comm, line.as_bytes(), LENT_BY_ROOT);
        }
        // Files that somebody other than root owns or can write to.
        system_files(system.path(), me + 1);
        refuses("not root's", "python3", MAINTAIN_LINE, LENT_BY_ROOT);
        system_files(system.path(), me);
        for part in [INSTALLED_MAINTAIN, folder, "/usr/local"] {
            let real = system.path().join(&part[1..]);
            let before = std::fs::metadata(&real).unwrap().permissions();
            for mode in [0o775, 0o757] {
                std::fs::set_permissions(&real, std::fs::Permissions::from_mode(mode)).unwrap();
                refuses(part, "python3", MAINTAIN_LINE, LENT_BY_ROOT);
            }
            std::fs::set_permissions(&real, before).unwrap();
        }
        // The same files, put right again, do qualify: the cases above refused
        // for the reason each one names.
        let table = tempfile::tempdir().unwrap();
        add_hidden(
            table.path(),
            4_900_214,
            1,
            "python3",
            Some(MAINTAIN_LINE),
            LENT_BY_ROOT,
        );
        gate(table.path()).unwrap();
        hide_executable_for_this_thread(None);
        // A link in its place, and a program that is not a Python script.
        let script = system.path().join(&INSTALLED_MAINTAIN[1..]);
        std::fs::rename(&script, script.with_file_name("moved")).unwrap();
        std::os::unix::fs::symlink("moved", &script).unwrap();
        refuses("link", "python3", MAINTAIN_LINE, LENT_BY_ROOT);
        for content in [&b"\x7fELF...."[..], &b"#!/bin/sh\nexec emuwiz-gui\n"[..]] {
            let _system = installed_maintenance(content);
            refuses("not Python", "python3", MAINTAIN_LINE, LENT_BY_ROOT);
        }
    }

    #[test]
    fn only_a_strict_python_shebang_qualifies() {
        for good in [
            &b"#!/usr/bin/env python3"[..],
            &b"#!/usr/bin/python3"[..],
            &b"#!/usr/bin/python3 -I"[..],
            &b"#!python3"[..],
            &b"#!/usr/bin/python3.12"[..],
            &b"#!/usr/bin/env python3.12"[..],
            &b"#!/usr/bin/python"[..],
        ] {
            assert!(python_shebang(good), "{}", String::from_utf8_lossy(good));
        }
        for bad in [
            &b"#!/bin/sh # python"[..],
            &b"#!/usr/bin/env sh python3"[..],
            &b"#!/usr/bin/env FOO=1 python3"[..],
            &b"#!/usr/bin/env /x/python3"[..],
            &b"#!/opt/emuwiz/emuwiz-gui"[..],
            &b"#! python3 emuwiz"[..],
            &b"python3"[..],
            &b"#!"[..],
            &b""[..],
            &b"#!/usr/bin/python3x"[..],
            &b"#!/usr/bin/env python-evil"[..],
            &b"#!/usr/bin/python3."[..],
            &b"#!/usr/bin/pythonista"[..],
        ] {
            assert!(!python_shebang(bad), "{}", String::from_utf8_lossy(bad));
        }
    }

    /// Real competing EmuWiz processes still close the gate, hidden or not,
    /// and so do wrappers that host one.
    #[test]
    fn genuine_competing_emuwiz_processes_still_refuse() {
        let _reset = Reset;
        for name in [
            "emuwiz",
            "emuwiz-gui",
            "archivefs-gui",
            "emuwiz-cli",
            "archivefs-cli",
        ] {
            let table = fake_table(name, 4_900_101, "81");
            let refusal = gate(table.path()).expect_err(name);
            assert!(refusal.contains(OLDER_WRITER_RUNNING), "{name}: {refusal}");
            set_process_root_for_this_thread(None);
        }
        let checkout = checkout_with_script("emuwiz-cargo-retention", PYTHON_SCRIPT, 0o755);
        let cases: &[(&str, &[u8])] = &[
            ("emuwiz", b"/opt/emuwiz/emuwiz\0"),
            ("emuwiz-gui", b"/opt/emuwiz/emuwiz-gui\0--open\0"),
            ("archivefs-gui", b"archivefs-gui\0"),
            ("emuwiz-cli", b"emuwiz-cli\0rename\0"),
            ("python3", b"/usr/bin/python3\0/opt/emuwiz/emuwiz-run.py\0"),
            ("sh", b"/bin/sh\0/opt/emuwiz/emuwiz-launch.sh\0--go\0"),
            // The housekeeping script's own name never exempts a program
            // that is itself EmuWiz.
            (
                "emuwiz-gui",
                b"/opt/emuwiz/emuwiz-gui\0scripts/emuwiz-cargo-retention\0",
            ),
        ];
        for (comm, cmdline) in cases {
            let table = tempfile::tempdir().unwrap();
            add_hidden_in(
                table.path(),
                4_900_102,
                comm,
                cmdline,
                Some(checkout.path()),
            );
            assert!(gate(table.path()).is_err(), "{comm} {cmdline:?}");
            hide_executable_for_this_thread(None);
        }
        // Unreadable comm or command line stays closed.
        let table = tempfile::tempdir().unwrap();
        let process = add_hidden(table.path(), 4_900_103, 1, "python3", None, PLAIN);
        assert!(candidate_executable(&process).is_err());
        assert!(gate(table.path()).is_err());
    }

    /// A stale emulator wrapper script started from an EmuWiz launch sandbox
    /// (folders named emuwiz, arguments naming emuwiz paths) is not EmuWiz:
    /// only the program's own identity counts, never directories or later
    /// arguments.
    #[test]
    fn a_wrapper_script_under_an_emuwiz_named_folder_is_not_a_writer() {
        let _reset = Reset;
        let cases: &[(&str, &[u8])] = &[
            (
                "Mesen",
                b"/bin/sh\0/tmp/emuwiz-rf773-test-1/bin/Mesen\0--doNotSaveSettings\0/sandbox/emuwiz/launch/x/media/primary\0",
            ),
            ("dash", b"/bin/dash\0-e\0/tmp/emuwiz-x/bin/Mesen\0/sandbox/emuwiz/a\0"),
            ("python3", b"/usr/bin/python3\0/opt/emuwiz/tools/run.py\0"),
            ("steam", b"/home/me/emuwiz/steam\0--x\0"),
        ];
        for (comm, cmdline) in cases {
            let table = tempfile::tempdir().unwrap();
            let process = add_hidden(table.path(), 4_900_071, 1, comm, Some(cmdline), PLAIN);
            assert!(
                candidate_executable(&process).unwrap().is_none(),
                "{comm} {cmdline:?}"
            );
            gate(table.path()).unwrap();
            hide_executable_for_this_thread(None);
        }
        // An interpreter running an EmuWiz-named script still is EmuWiz.
        let table = tempfile::tempdir().unwrap();
        let process = add_hidden(
            table.path(),
            4_900_072,
            1,
            "sh",
            Some(b"/bin/sh\0/x/emuwiz-launch.sh\0"),
            PLAIN,
        );
        assert!(candidate_executable(&process).is_err());
    }

    /// An EmuWiz-named process whose `exe` is hidden cannot prove a
    /// registration (a record needs the executable identity), so it blocks.
    #[test]
    fn a_hidden_emuwiz_cannot_be_a_registered_writer() {
        let _reset = Reset;
        let table = tempfile::tempdir().unwrap();
        let process = add_hidden(
            table.path(),
            4_900_062,
            1,
            "emuwiz",
            Some(b"/usr/bin/emuwiz\0"),
            PLAIN,
        );
        assert!(candidate_executable(&process).is_err());
        assert!(gate(table.path()).is_err());
    }

    /// Other users' processes are not inspected by this gate: it protects
    /// the current user's journals and registry. Unchanged by the hidden
    /// process rule.
    #[test]
    fn a_process_of_another_user_is_not_inspected() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let init = Path::new("/proc/1");
        if std::fs::metadata(init).is_err() {
            return;
        }
        assert!(candidate_executable(init).unwrap().is_none());
    }

    /// Read-only probe of the REAL /proc (run by hand with `--ignored
    /// --nocapture`): what the old rule (refuse every hidden process that is
    /// not a listed system program) and the current rule say about each
    /// running process. Writes nothing.
    #[test]
    #[ignore = "inspects the real /proc; run by hand"]
    fn real_proc_probe() {
        let (mut old_refused, mut new_refused, mut hidden) = (0, 0, 0);
        for entry in std::fs::read_dir("/proc").unwrap().flatten() {
            let path = entry.path();
            if !entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.parse::<u32>().is_ok())
            {
                continue;
            }
            let Err(error) = read_executable_link(&path) else {
                continue;
            };
            if error.kind() != std::io::ErrorKind::PermissionDenied {
                continue;
            }
            use std::os::unix::fs::MetadataExt;
            if std::fs::metadata(&path).map_or(true, |m| m.uid() != unsafe { libc::geteuid() }) {
                continue;
            }
            hidden += 1;
            let old = known_hidden_program(&path).is_none();
            let new = candidate_executable(&path).is_err();
            old_refused += usize::from(old);
            new_refused += usize::from(new);
            println!(
                "hidden {} old_refuses={old} new_refuses={new}",
                describe_process(&path)
            );
        }
        println!(
            "SUMMARY same-user hidden={hidden} old_refused={old_refused} new_refused={new_refused}"
        );
    }

    /// Writes the registration a sealing-capable instance would write.
    fn register(root: &Path, pid: u32) {
        let text = registration_text(
            &start_time(root, pid).unwrap(),
            executable_identity(root, pid).unwrap(),
        );
        let registry = registrations_dir().unwrap();
        std::fs::create_dir_all(&registry).unwrap();
        std::fs::write(registry.join(pid.to_string()), text).unwrap();
    }

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_process_root_for_this_thread(None);
            hide_executable_for_this_thread(None);
            SYSTEM_FILES.with(|cell| *cell.borrow_mut() = None);
        }
    }

    /// Writes the runtime-registry records a read-only instance would write.
    fn register_reader(root: &Path, pid: u32) {
        let (started, identity) = (
            start_time(root, pid).unwrap(),
            executable_identity(root, pid).unwrap(),
        );
        let base = runtime_base();
        let sealed = runtime_registry_in(&base, SEALED_WRITERS_DIR, true).unwrap();
        let finalise = runtime_registry_in(&base, FINALISE_WRITERS_DIR, true).unwrap();
        write_record(&sealed, pid, &registration_text(&started, identity)).unwrap();
        write_record(&finalise, pid, &finalise_text(&started, identity)).unwrap();
    }

    #[test]
    fn a_reader_registered_only_at_runtime_keeps_both_gates_open() {
        let table = fake_table("emuwiz-cli", 4_600_001, "61");
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        // Unregistered: an older writer, as before.
        assert_eq!(older_writers().len(), 1);
        assert!(is_older_writer_refusal(&check().unwrap_err()));
        register_reader(table.path(), 4_600_001);
        assert!(older_writers().is_empty());
        check().unwrap();
        check_finalise().unwrap();
        // Nothing of the reader's went into the data-directory registries.
        let data_record = registrations_dir().unwrap().join("4600001");
        assert!(!data_record.exists());
        assert!(
            !finalise_registrations_dir()
                .unwrap()
                .join("4600001")
                .exists()
        );
    }

    #[test]
    fn stale_or_forged_runtime_records_are_not_honoured_and_are_cleaned() {
        let table = fake_table("emuwiz", 4_700_001, "71");
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        let sealed = runtime_registry_in(&runtime_base(), SEALED_WRITERS_DIR, true).unwrap();
        let identity = executable_identity(table.path(), 4_700_001).unwrap();
        for forged in [
            registration_text("70", identity), // pid reused: other start
            registration_text("71", (identity.0, identity.1 + 1)), // other executable
            "protocol=unsealed\n".to_string(),
        ] {
            std::fs::write(sealed.join("4700001"), forged).unwrap();
            assert_eq!(older_writers().len(), 1);
            assert!(
                !sealed.join("4700001").exists(),
                "a forged record is removed"
            );
        }
        // A valid record reached through a symlink is not a registration.
        let real = table.path().join("elsewhere");
        std::fs::write(
            &real,
            registration_text(&start_time(table.path(), 4_700_001).unwrap(), identity),
        )
        .unwrap();
        std::os::unix::fs::symlink(&real, sealed.join("4700001")).unwrap();
        assert_eq!(older_writers().len(), 1);
    }

    #[test]
    fn an_unsafe_runtime_base_is_never_used() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = tempfile::tempdir().unwrap();
        let open = scratch.path().join("group-writable");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o770)).unwrap();
        let private = scratch.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = scratch.path().join("link");
        std::os::unix::fs::symlink(&private, &link).unwrap();
        let missing = scratch.path().join("missing");
        for unsafe_base in [&open, &link, &missing] {
            assert!(runtime_registry_in(unsafe_base, SEALED_WRITERS_DIR, true).is_none());
        }
        assert!(!missing.exists(), "the base is never created");
        assert!(runtime_registry_in(&private, SEALED_WRITERS_DIR, true).is_some());
        // A level made group-writable afterwards is refused too.
        std::fs::set_permissions(
            private.join(RUNTIME_REGISTRY_NAME),
            std::fs::Permissions::from_mode(0o750),
        )
        .unwrap();
        assert!(runtime_registry_in(&private, SEALED_WRITERS_DIR, false).is_none());
    }

    #[test]
    fn a_reader_registration_writes_only_the_runtime_registry_and_is_released() {
        let table = tempfile::tempdir().unwrap();
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        let pid = std::process::id().to_string();
        let registration = register_reader_at_startup().unwrap();
        let sealed = runtime_registry_in(&runtime_base(), SEALED_WRITERS_DIR, false).unwrap();
        let finalise = runtime_registry_in(&runtime_base(), FINALISE_WRITERS_DIR, false).unwrap();
        assert!(sealed.join(&pid).is_file() && finalise.join(&pid).is_file());
        assert!(!registrations_dir().unwrap().join(&pid).exists());
        assert!(!finalise_registrations_dir().unwrap().join(&pid).exists());
        drop(registration);
        assert!(!sealed.join(&pid).exists() && !finalise.join(&pid).exists());
    }

    #[test]
    fn an_unreadable_process_table_closes_the_gate_instead_of_opening_it() {
        let scratch = tempfile::tempdir().unwrap();
        let not_a_directory = scratch.path().join("proc-is-a-file");
        std::fs::write(&not_a_directory, b"").unwrap();
        for root in [scratch.path().join("no-such-proc"), not_a_directory] {
            set_process_root_for_this_thread(Some(root.clone()));
            let _reset = Reset;
            for refusal in [check().unwrap_err(), check_finalise().unwrap_err()] {
                assert!(
                    refusal.contains("cannot inspect running processes"),
                    "{refusal}"
                );
                assert!(refusal.contains("Nothing was changed"), "{refusal}");
            }
            // Display lists stay empty, but they never gate anything.
            assert!(older_writers().is_empty());
        }
        // A readable, empty table is the normal open gate.
        let empty = tempfile::tempdir().unwrap();
        set_process_root_for_this_thread(Some(empty.path().to_path_buf()));
        let _reset = Reset;
        check().unwrap();
    }

    #[test]
    fn an_unregistered_older_emuwiz_closes_the_gate() {
        for (index, name) in EMUWIZ_EXECUTABLES.iter().enumerate() {
            let pid = 4_000_001 + index as u32 * 10;
            let table = fake_table(name, pid, "777");
            set_process_root_for_this_thread(Some(table.path().to_path_buf()));
            let _reset = Reset;
            assert_eq!(older_writers().len(), 1, "{name}");
            let refusal = check().unwrap_err();
            assert!(is_older_writer_refusal(&refusal), "{refusal}");
            assert!(refusal.contains(&format!("PID {pid}")), "{refusal}");
        }
    }

    #[test]
    fn two_new_instances_and_gui_with_cli_do_not_block_each_other() {
        for (first, second) in [("emuwiz", "emuwiz-gui"), ("emuwiz", "emuwiz-cli")] {
            let table = tempfile::tempdir().unwrap();
            add_process(table.path(), first, 4_100_001, "11");
            add_process(table.path(), second, 4_100_002, "12");
            set_process_root_for_this_thread(Some(table.path().to_path_buf()));
            let _reset = Reset;
            register(table.path(), 4_100_001);
            register(table.path(), 4_100_002);
            assert!(older_writers().is_empty(), "{first} + {second}");
            assert!(check().is_ok());
        }
    }

    #[test]
    fn an_old_instance_beside_a_new_one_still_closes_the_gate() {
        let table = tempfile::tempdir().unwrap();
        add_process(table.path(), "emuwiz", 4_200_001, "21");
        add_process(table.path(), "emuwiz", 4_200_002, "22");
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        register(table.path(), 4_200_001);
        let older = older_writers();
        assert_eq!(
            older.iter().map(|w| w.pid).collect::<Vec<_>>(),
            vec![4_200_002]
        );
        assert!(is_older_writer_refusal(&check().unwrap_err()));
    }

    /// A table with this test process itself ("emuwiz") and one more
    /// unregistered "emuwiz" process: started by `parent`, running this
    /// process's own program file or, with `own_file` false, another file of
    /// the same name. Returns the table and the other process's PID.
    fn table_with_own_process_and_one_more(
        parent: u32,
        own_file: bool,
    ) -> (tempfile::TempDir, u32) {
        let own = std::process::id();
        let other = own + 1;
        let table = fake_table("emuwiz", own, "71");
        if own_file {
            let process = table.path().join(other.to_string());
            std::fs::create_dir_all(&process).unwrap();
            let program =
                std::fs::read_link(table.path().join(own.to_string()).join("exe")).unwrap();
            std::os::unix::fs::symlink(program, process.join("exe")).unwrap();
        } else {
            add_process(table.path(), "emuwiz", other, "72");
        }
        std::fs::write(
            table.path().join(other.to_string()).join("stat"),
            format!("{other} (emuwiz) S {parent} 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 72 0 0"),
        )
        .unwrap();
        (table, other)
    }

    fn found_by_both_lists() -> (Vec<u32>, Vec<u32>) {
        let pids = |writers: Vec<OlderWriter>| writers.iter().map(|w| w.pid).collect::<Vec<_>>();
        (
            pids(try_older_writers().unwrap().0),
            pids(try_finalise_incompatible_writers().unwrap()),
        )
    }

    #[test]
    fn a_helper_this_process_started_from_its_own_program_file_closes_neither_gate() {
        let (table, _) = table_with_own_process_and_one_more(std::process::id(), true);
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        assert_eq!(found_by_both_lists(), (vec![], vec![]));
        check().unwrap();
        check_finalise().unwrap();
    }

    #[test]
    fn a_child_of_this_process_running_another_emuwiz_file_still_closes_both_gates() {
        let (table, child) = table_with_own_process_and_one_more(std::process::id(), false);
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        assert_eq!(found_by_both_lists(), (vec![child], vec![child]));
        let refusal = check().unwrap_err();
        assert!(is_older_writer_refusal(&refusal), "{refusal}");
        assert!(refusal.contains(&format!("PID {child}")), "{refusal}");
    }

    #[test]
    fn a_process_running_this_program_file_that_this_process_did_not_start_still_closes_both_gates()
    {
        let (table, stranger) = table_with_own_process_and_one_more(1, true);
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        assert_eq!(found_by_both_lists(), (vec![stranger], vec![stranger]));
        let refusal = check().unwrap_err();
        assert!(is_older_writer_refusal(&refusal), "{refusal}");
        assert!(refusal.contains(&format!("PID {stranger}")), "{refusal}");
    }

    #[test]
    fn stale_reused_and_forged_registrations_are_not_honoured_and_are_cleaned() {
        let table = tempfile::tempdir().unwrap();
        add_process(table.path(), "emuwiz", 4_300_001, "31");
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        let registry = registrations_dir().unwrap();
        std::fs::create_dir_all(&registry).unwrap();
        let record = registry.join("4300001");
        // A bare marker (the earlier format) is not a registration.
        std::fs::write(&record, "31").unwrap();
        assert_eq!(older_writers().len(), 1);
        assert!(!record.exists(), "a non-registration is removed");
        // A crashed process's record reused by another start time.
        register(table.path(), 4_300_001);
        std::fs::write(
            table.path().join("4300001").join("stat"),
            "4300001 (emuwiz) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 99 0 0",
        )
        .unwrap();
        assert_eq!(older_writers().len(), 1);
        assert!(!record.exists(), "a stale record is removed");
        // A record for a process that no longer exists is swept.
        std::fs::write(registry.join("4300999"), "protocol=sealed-journal-v1").unwrap();
        assert!(check().is_err());
        assert!(!registry.join("4300999").exists());
    }

    #[test]
    fn startup_registration_is_atomic_declares_the_protocol_and_is_released() {
        let empty = tempfile::tempdir().unwrap();
        set_process_root_for_this_thread(Some(empty.path().to_path_buf()));
        let _reset = Reset;
        let path = registrations_dir()
            .unwrap()
            .join(std::process::id().to_string());
        {
            let _registration = register_at_startup().unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.starts_with("protocol=sealed-journal-v1\n"), "{text}");
            assert!(text.contains("exe_ino="), "{text}");
        }
        assert!(!path.exists(), "released when the program ends");
    }
    /// Writes the registration of a build that also reads the Finalise states.
    fn register_finalise(root: &Path, pid: u32) {
        let text = finalise_text(
            &start_time(root, pid).unwrap(),
            executable_identity(root, pid).unwrap(),
        );
        let registry = finalise_registrations_dir().unwrap();
        std::fs::create_dir_all(&registry).unwrap();
        std::fs::write(registry.join(pid.to_string()), text).unwrap();
    }

    #[test]
    fn a_sealing_build_that_cannot_read_finalised_journals_blocks_only_finalising() {
        let table = tempfile::tempdir().unwrap();
        add_process(table.path(), "emuwiz", 4_400_001, "41");
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        register(table.path(), 4_400_001);
        // Ordinary journal work still shares with it, exactly as before.
        assert!(older_writers().is_empty());
        assert!(check().is_ok());
        // Finalising does not.
        let refusal = check_finalise().unwrap_err();
        assert!(refusal.contains(FINALISE_INCOMPATIBLE_WRITER), "{refusal}");
        assert!(refusal.contains("PID 4400001"), "{refusal}");
        assert!(!is_older_writer_refusal(&refusal));
        // Once that process is a finalise-capable build, it no longer blocks.
        register_finalise(table.path(), 4_400_001);
        assert!(check_finalise().is_ok());
    }

    #[test]
    fn an_unsealed_older_emuwiz_blocks_finalising_through_the_ordinary_gate() {
        let table = tempfile::tempdir().unwrap();
        add_process(table.path(), "archivefs-gui", 4_500_001, "51");
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        assert!(is_older_writer_refusal(&check_finalise().unwrap_err()));
    }

    #[test]
    fn stale_reused_and_forged_finalise_registrations_are_not_honoured() {
        let table = tempfile::tempdir().unwrap();
        add_process(table.path(), "emuwiz", 4_600_001, "61");
        set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let _reset = Reset;
        register(table.path(), 4_600_001);
        let registry = finalise_registrations_dir().unwrap();
        std::fs::create_dir_all(&registry).unwrap();
        // A bare marker and a wrong protocol are not registrations.
        for forged in ["61", "protocol=sealed-journal-v1\nstart=61\n"] {
            std::fs::write(registry.join("4600001"), forged).unwrap();
            assert!(check_finalise().is_err(), "{forged}");
        }
        // A genuine record for a pid reused by another start time.
        register_finalise(table.path(), 4_600_001);
        assert!(check_finalise().is_ok());
        std::fs::write(
            table.path().join("4600001").join("stat"),
            "4600001 (emuwiz) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 99 0 0",
        )
        .unwrap();
        assert!(check_finalise().is_err());
    }

    #[test]
    fn startup_registers_finalise_capability_and_releases_it() {
        let empty = tempfile::tempdir().unwrap();
        set_process_root_for_this_thread(Some(empty.path().to_path_buf()));
        let _reset = Reset;
        let path = finalise_registrations_dir()
            .unwrap()
            .join(std::process::id().to_string());
        {
            let _registration = register_at_startup().unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.starts_with("protocol=finalised-state-v1\n"), "{text}");
        }
        assert!(!path.exists());
    }

    /// Runs `register` on many threads released together by a barrier, all
    /// sharing one fresh registry (same fake process root), and returns every
    /// failure. Each round uses a new directory, so every call is a first-time
    /// registration that must stage and rename.
    fn concurrent_first_registrations(
        register: fn() -> Result<(), String>,
        registry: fn() -> PathBuf,
    ) -> Vec<String> {
        const THREADS: usize = 32;
        const ROUNDS: usize = 40;
        let mut failures = Vec::new();
        for _ in 0..ROUNDS {
            let root = tempfile::tempdir().unwrap();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
            let workers: Vec<_> = (0..THREADS)
                .map(|_| {
                    let root = root.path().to_path_buf();
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        set_process_root_for_this_thread(Some(root));
                        let _reset = Reset;
                        barrier.wait();
                        register()
                    })
                })
                .collect();
            for worker in workers {
                if let Err(error) = worker.join().unwrap() {
                    failures.push(error);
                }
            }
            set_process_root_for_this_thread(Some(root.path().to_path_buf()));
            let _reset = Reset;
            let dir = registry();
            let names: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            // Exactly the one record; no staging file is left behind.
            assert_eq!(names, vec![std::process::id().to_string()], "{dir:?}");
        }
        failures
    }

    #[test]
    fn concurrent_first_finalise_registrations_in_one_process_all_succeed() {
        let failures = concurrent_first_registrations(register_finalise_self, || {
            finalise_registrations_dir().unwrap()
        });
        assert!(
            failures.is_empty(),
            "{} failed: {failures:?}",
            failures.len()
        );
    }

    #[test]
    fn concurrent_first_reader_records_in_one_process_all_succeed() {
        fn register() -> Result<(), String> {
            let dir = runtime_registry_in(&runtime_base(), FINALISE_WRITERS_DIR, true).unwrap();
            write_record(&dir, std::process::id(), "reader record\n")
        }
        let failures = concurrent_first_registrations(register, || {
            runtime_registry_in(&runtime_base(), FINALISE_WRITERS_DIR, false).unwrap()
        });
        assert!(
            failures.is_empty(),
            "{} failed: {failures:?}",
            failures.len()
        );
    }

    #[test]
    fn a_failed_publication_is_reported_and_removes_only_its_own_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        let unrelated = dir.path().join(format!(".{}.staging", std::process::id()));
        std::fs::write(&unrelated, b"not ours").unwrap();
        // A directory at the record's name makes the final rename fail.
        let path = dir.path().join("record");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("keep"), b"").unwrap();
        let error = publish_record(dir.path(), &path, "text").unwrap_err();
        assert_ne!(error.kind(), std::io::ErrorKind::NotFound, "{error}");
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        let unrelated_name = unrelated.file_name().unwrap().to_str().unwrap().to_owned();
        assert_eq!(names, vec![unrelated_name, "record".to_owned()]);
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"not ours");
        // A registration that hits the same failure fails closed.
        std::fs::create_dir(dir.path().join("1")).unwrap();
        let refusal = write_record(dir.path(), 1, "text").unwrap_err();
        assert!(
            refusal.starts_with("cannot register this read-only EmuWiz: "),
            "{refusal}"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }
}
