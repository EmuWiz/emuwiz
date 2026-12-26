use super::*;
use crate::{
    emulator_environment::retroarch::{FLATPAK_APP_ID, ProfileKind, ProfileRef, ProfileScope},
    launch::{
        RetroArchCommand,
        process_spawn::{self, PreparedProcessCommand, ProcessExitReport, WatchedProcess},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::Write,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::fs::{FileExt, OpenOptionsExt, PermissionsExt},
    },
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32},
    },
    time::Duration,
};
const OBSERVER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sram-observer.so"));
struct Lease {
    root: PathBuf,
    file: File,
    _directory: File,
}
impl Lease {
    fn register(root: &Path, id: &str) -> Result<Self, String> {
        use std::os::fd::AsRawFd;
        let directory = File::open(root).map_err(|e| e.to_string())?;
        let pinned = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
        let root = pinned.as_path();
        let result = Self::register_inner(root, id, &directory);
        if result.is_err() {
            use std::os::unix::ffi::OsStrExt;
            if let Ok(path) =
                std::ffi::CString::new(root.join("coordination-uncertain").as_os_str().as_bytes())
            {
                unsafe {
                    libc::mkdir(path.as_ptr(), 0o700);
                }
            }
        }
        result
    }
    fn register_inner(root: &Path, id: &str, directory: &File) -> Result<Self, String> {
        if root.join("coordination-uncertain").exists() {
            return Err("SRAM coordination needs review after an unobserved session".into());
        }
        let coordination = lock(root)?;
        let path = root.join(format!("active-{id}.lease"));
        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .map_err(|e| e.to_string())?;
        flock(&file, libc::LOCK_EX | libc::LOCK_NB)?;
        file.write_all(b"0").map_err(|e| e.to_string())?;
        let mut count = 0;
        for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
            let p = entry.map_err(|e| e.to_string())?.path();
            if p == path || p.extension().and_then(|s| s.to_str()) != Some("lease") {
                continue;
            }
            count += 1;
            if count > 4096 {
                return Err("Capture lease limit exceeded".into());
            }
            let other = private_rw(&p)?;
            let mut value = [0];
            if other.metadata().map_err(|e| e.to_string())?.len() != 1
                || other.read_at(&mut value, 0).map_err(|e| e.to_string())? != 1
                || !matches!(value[0], b'0' | b'!')
                || !p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("active-"))
            {
                return Err(
                    "Unknown or malformed session lease; review coordination metadata".into(),
                );
            }
            if flock(&other, libc::LOCK_EX | libc::LOCK_NB).is_ok() {
                let held = Stamp::from_metadata(&other.metadata().map_err(|e| e.to_string())?);
                let named =
                    Stamp::from_metadata(&fs::symlink_metadata(&p).map_err(|e| e.to_string())?);
                if held != named {
                    return Err("Coordination lease identity changed".into());
                }
                fs::remove_file(&p).map_err(|e| e.to_string())?;
            } else {
                other.write_at(b"!", 0).map_err(|e| e.to_string())?;
                file.write_at(b"!", 0).map_err(|e| e.to_string())?;
            }
        }
        drop(coordination);
        let retained = directory.try_clone().map_err(|e| e.to_string())?;
        let own_root = PathBuf::from(format!("/proc/self/fd/{}", retained.as_raw_fd()));
        Ok(Self {
            root: own_root,
            file,
            _directory: retained,
        })
    }

    fn untainted(&self) -> bool {
        let mut b = [0];
        self.file
            .read_at(&mut b, 0)
            .is_ok_and(|n| n == 1 && b[0] == b'0')
    }
}
// Keep the filename after the watched parent exits: an inherited descriptor
// can still hold the flock in a descendant. A later registration reaps only
// unlocked, identity-checked coordination metadata under the global lock.
fn flock(file: &File, how: i32) -> Result<(), String> {
    if unsafe { libc::flock(file.as_raw_fd(), how) } < 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(())
    }
}
fn private_rw(path: &Path) -> Result<File, String> {
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| e.to_string())?;
    let m = f.metadata().map_err(|e| e.to_string())?;
    let s = Stamp::from_metadata(&m);
    if !m.is_file() || s.links != 1 || s.mode & 0o077 != 0 || s.uid != unsafe { libc::geteuid() } {
        return Err("Unsafe capture coordination file".into());
    }
    Ok(f)
}
pub(super) struct Lock(File);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = flock(&self.0, libc::LOCK_UN);
    }
}
pub(super) fn lock(root: &Path) -> Result<Lock, String> {
    let f = private_rw(&root.join("coordination.lock"))?;
    flock(&f, libc::LOCK_EX)?;
    Ok(Lock(f))
}
fn baseline(root: &Path) -> Result<BTreeSet<PathBuf>, String> {
    fn walk(path: &Path, out: &mut BTreeSet<PathBuf>, depth: usize) -> Result<(), String> {
        if depth > 16 || out.len() > 4096 {
            return Err("Save scope exceeds capture bounds".into());
        }
        for e in fs::read_dir(path).map_err(|e| e.to_string())? {
            let p = e.map_err(|e| e.to_string())?.path();
            let m = fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
            if m.file_type().is_symlink() {
                return Err("Linked save scope cannot be attested".into());
            }
            if m.is_dir() {
                walk(&p, out, depth + 1)?;
            } else if m.is_file() {
                out.insert(p);
            } else {
                return Err("Special save scope object refused".into());
            }
        }
        Ok(())
    }
    let mut out = BTreeSet::new();
    walk(root, &mut out, 0)?;
    Ok(out)
}
struct Prepared {
    ctx: Context,
    _objects: Vec<File>,
    store: store::Store,
    session: String,
    lease: Lease,
    before: BTreeSet<PathBuf>,
    eligible: BTreeMap<PathBuf, SramOrigin>,
    /// Every save path any origin record names, for any game.
    claimed: BTreeSet<PathBuf>,
    /// Those a record names for a game other than this one.
    other_games: BTreeSet<PathBuf>,
    /// Saves with a record under exactly this session's context.
    same_context: BTreeSet<PathBuf>,
    /// Saves with a record that differs from this session's context.
    recorded_differently: BTreeSet<PathBuf>,
    _scratch: tempfile::TempDir,
    library: PathBuf,
    /// Set for an attested Play with cheats run.
    cheats: Option<CheatRunAttestation>,
    /// The settings file RetroArch is started with: the real settings, or
    /// for an attested Play with cheats run its composed settings (proved by
    /// `attested_config`), as they were when proved. The observer watches
    /// this file; the real settings are still checked unchanged at the end.
    launch_config: Object,
    /// That file, held open from its proof to the end of the session, so
    /// its bytes can be checked again even after the launch folder is gone.
    launch_file: File,
    /// Its proved bytes, read once through `launch_file` and checked against
    /// the proof, for the end-of-session comparison.
    launch_bytes: Vec<u8>,
    /// The HOME the launched RetroArch inherits, against which RetroArch
    /// writes `~/` paths when it saves its settings on exit.
    launch_home: Option<PathBuf>,
    /// The selected installation's own settings values, measured or sealed
    /// at launch, which the end-of-session comparison uses unchanged.
    defaults: Option<super::settings_check::Defaults>,
    /// The launch's own kind of core, which the scope is found for again
    /// at the end.
    core_stem: String,
    /// The launch's own RetroArch profile, whose scope is found again at the
    /// end.
    profile: ProfileRef,
    /// The core path RetroArch was given; at the end it must still be the
    /// recorded core file (a link not pointed elsewhere meanwhile).
    core_link: PathBuf,
}
impl Prepared {
    fn new(
        command: &RetroArchCommand,
        cheats: Option<&CheatRunAttestation>,
    ) -> Result<Self, String> {
        if !observation_supported(command) {
            return Err(UNSUPPORTED_LAUNCH.into());
        }
        if std::env::vars_os().any(|(k, v)| k.to_string_lossy().starts_with("LD_") && !v.is_empty())
        {
            return Err(
                "Existing dynamic-loader overrides prevent trusted SRAM observation".into(),
            );
        }
        let flatpak = command.selection.profile.profile_kind == ProfileKind::Flatpak;
        // A launch may measure the installation's own settings values.
        let (scope, defaults) = discover_scope(
            command.selection.profile,
            Some(&command.selection.core_stem),
            true,
        )?;
        let launch_config = launch_settings(
            retroarch_arguments(command.selection.profile, &command.arguments)?,
            &scope,
            cheats,
        )?;
        let (cartridge, container, game, rom) = cartridge_of(
            &command.selection,
            crate::game_identity::inspect_library_game_identity,
        )?;
        if cheats.is_some_and(|a| !a.game_sha256.eq_ignore_ascii_case(&cartridge.sha256)) {
            return Err("The cheat run's attestation names another game".into());
        }
        // What runs: the native executable started, or the installed program
        // a Flatpak sandbox runs (`flatpak` itself only starts it).
        let (executable, exe) = if flatpak {
            program_object(&scope.selected_executable)?
        } else {
            object(&command.executable)?
        };
        let (core, library_file) = object(&real_core(&command.selection.core_library)?)?;
        if scope.selected_executable != executable.path || scope.selected_core != core.path {
            return Err(
                "Selected native installation/core changed during capture preparation".into(),
            );
        }
        if flatpak {
            sandbox_sees_the_same_paths(
                &scope,
                launch_config
                    .as_ref()
                    .map(|(config, _)| config.path.as_path()),
                &command.arguments,
            )?;
        }
        let ctx = Context {
            cartridge,
            container,
            cartridge_identity: game,
            executable,
            core,
            scope,
        };
        let store = store::Store::open(&catalogue_root()?, true)?;
        // Existing records made with this exact settings file can be
        // compared by what it says about saves from now on (S4 migration).
        store.remember_settings(&ctx.scope)?;
        let session = store::session_id()?;
        let lease = Lease::register(&store.root, &session)?;
        let before = baseline(&ctx.scope.saves)?;
        let mut eligible = BTreeMap::new();
        let mut claims: BTreeMap<PathBuf, Context> = BTreeMap::new();
        // Saves with a record under exactly this context, whatever their
        // bytes are now; and saves whose record differs from this context
        // in any detail, the exact settings file included.
        let mut same_context = BTreeSet::new();
        let mut recorded_differently = BTreeSet::new();
        let put_back = PutBack::recorded();
        for receipt in store.receipts()? {
            for mut origin in receipt.origins {
                if origin.context == ctx {
                    same_context.insert(origin.artifact.path.clone());
                }
                if !strictly_same(&origin.context, &ctx) {
                    recorded_differently.insert(origin.artifact.path.clone());
                }
                if let Some(previous) =
                    claims.insert(origin.artifact.path.clone(), origin.context.clone())
                    && previous.cartridge.sha256 != origin.context.cartridge.sha256
                {
                    return Err("Conflicting historical artifact ownership".into());
                }
                // The recorded bytes, also when put back by a restore or
                // its Undo as a new file (see `as_now`).
                if origin.context == ctx
                    && origin.state == OriginState::Associated
                    && !eligible.contains_key(&origin.artifact.path)
                    && let Ok(now) = as_now(&origin.artifact, &put_back)
                {
                    origin.artifact = now;
                    eligible.insert(origin.artifact.path.clone(), origin);
                }
            }
        }
        // A save the person confirmed as this game's (never withdrawn) may
        // be read like a recorded one, while everything is still as sealed.
        for adopted in adopt::live(&store)? {
            if let Some(previous) =
                claims.insert(adopted.artifact.path.clone(), adopted.context.clone())
                && previous.cartridge.sha256 != adopted.context.cartridge.sha256
            {
                return Err("Conflicting historical artifact ownership".into());
            }
            if adopted.context == ctx
                && !eligible.contains_key(&adopted.artifact.path)
                && let Ok(now) = as_now(&adopted.artifact, &put_back)
            {
                let mut origin = adopted.origin();
                origin.artifact = now;
                eligible.insert(origin.artifact.path.clone(), origin);
            }
        }
        let scratch = tempfile::Builder::new()
            .prefix("emuwiz-sram-observer-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let library = scratch.path().join("observer.so");
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&library)
            .map_err(|e| e.to_string())?;
        f.write_all(OBSERVER)
            .and_then(|_| f.sync_all())
            .map_err(|e| e.to_string())?;
        fs::set_permissions(&library, fs::Permissions::from_mode(0o500))
            .map_err(|e| e.to_string())?;
        store.publish(
            &format!("{session}.pending"),
            &Receipt {
                version: 1,
                session: session.clone(),
                context: ctx.clone(),
                origins: Vec::new(),
                reason: Some(
                    "Capture pending; no association until a complete witnessed exit".into(),
                ),
            },
        )?;
        let (launch_config, launch_file) = match launch_config {
            Some(attested) => attested,
            None => (
                ctx.scope.configuration.clone(),
                open_object(&ctx.scope.configuration.path)?,
            ),
        };
        let launch_bytes = read_held(&launch_file, &launch_config)?;
        if sha(&launch_bytes) != launch_config.sha256 {
            return Err("Launch settings changed before the session started".into());
        }
        // The observed spawn keeps this process's environment (it adds only
        // the observer's own variables), so RetroArch's HOME is this one.
        let launch_home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute());
        Ok(Self {
            ctx: ctx.clone(),
            _objects: vec![
                rom,
                exe,
                library_file,
                open_directory(&ctx.scope.saves, false)?,
                open_object(&ctx.scope.configuration.path)?,
            ],
            launch_config,
            launch_file,
            launch_bytes,
            launch_home,
            defaults,
            core_stem: command.selection.core_stem.clone(),
            profile: command.selection.profile,
            core_link: command.selection.core_library.clone(),
            store,
            session,
            lease,
            before,
            other_games: claims
                .iter()
                .filter(|(_, context)| context.cartridge.sha256 != ctx.cartridge.sha256)
                .map(|(path, _)| path.clone())
                .collect(),
            claimed: claims.into_keys().collect(),
            same_context,
            recorded_differently,
            eligible,
            _scratch: scratch,
            library,
            cheats: cheats.cloned(),
        })
    }
    fn finish(self, report: &ProcessExitReport, transcript: Result<protocol::Transcript, String>) {
        // The run is over, so this can no longer change.
        let cheats_used = self.cheats.as_ref().is_some_and(|c| c.used.get());
        let mut reason = None;
        let mut origins = Vec::new();
        let mut candidates = Vec::new();
        let coordination = lock(&self.lease.root);
        let result = (|| -> Result<(), String> {
            if self.store.root.join("coordination-uncertain").exists() {
                return Err("SRAM session coordination is uncertain; no association".into());
            }
            self.store.revalidate_key()?;
            if coordination.is_err() {
                return Err("Capture coordination became unavailable".into());
            }
            if !report.status.as_ref().is_ok_and(|s| s.success()) {
                return Err(
                    "Interrupted or unsuccessful emulator session; no new provenance".into(),
                );
            }
            if !self.lease.untainted() {
                return Err("Concurrent Blue emulator sessions; no new provenance".into());
            }
            current_game(self.ctx.game_file())?;
            current(&self.ctx.core)?;
            if real_core(&self.core_link)? != self.ctx.core.path {
                return Err("The selected core now names another file; no association".into());
            }
            current(&self.ctx.executable)?;
            // A cheat session reads a composed file, and the person's own
            // settings file must not change at all meanwhile. Plain Play
            // reads the person's own file, which RetroArch may rewrite on
            // exit: the scope found at the end (below) must still say the
            // same about everything that decides save provenance.
            if self.cheats.is_some() {
                current(&self.ctx.scope.configuration)?;
            }
            unchanged_since_launch(
                &self.launch_file,
                &self.launch_config,
                &self.launch_bytes,
                self.launch_home.as_deref(),
                self.defaults.as_ref(),
            )?;
            if discover_scope(self.profile, Some(&self.core_stem), false)?.0 != self.ctx.scope {
                return Err("Selected save configuration scope changed".into());
            }
            if let Some(attestation) = &self.cheats {
                let root =
                    crate::save_snapshots::default_snapshot_root().map_err(|e| e.to_string())?;
                pre_cheat_backups_hold(&root, attestation, &self.ctx.scope.saves)?;
            }
            let t = transcript?;
            if !t.complete() {
                let lapsed =
                    tracking_lapsed(&t, &self.claimed, &self.other_games, &self.same_context);
                if lapsed || made_before_tracking(&t, &self.claimed) {
                    // What each such save is now, sealed for the person to
                    // confirm later (see `adopt`): what the game wrote, as
                    // observed, or the file it read and left.
                    for path in t.unrecorded() {
                        let seen = match t.artifacts.get(path) {
                            Some(written) => current(written).map(|()| written.clone()),
                            None => object(path).map(|(o, _)| o),
                        };
                        if let Ok(seen) = seen {
                            candidates.push(seen);
                        }
                    }
                    return Err(if lapsed {
                        super::SAVE_TRACKING_LAPSED
                    } else {
                        super::SAVE_MADE_BEFORE_TRACKING
                    }
                    .into());
                }
                return Err(t.reason.clone().unwrap_or_else(|| {
                    if t.unrecorded().is_empty() {
                        "Incomplete native observer lifecycle".into()
                    } else {
                        protocol::UNRECORDED_OPEN.into()
                    }
                }));
            }
            for artifact in t.artifacts.into_values() {
                if self.before.contains(&artifact.path)
                    && !self.eligible.contains_key(&artifact.path)
                {
                    continue;
                }
                current(&artifact)?;
                // What was read at the start may rest on a confirmation; it
                // counts only if that confirmation still stands now.
                let continues = self
                    .eligible
                    .get(&artifact.path)
                    .and_then(|e| e.confirmation())
                    .map(str::to_owned);
                if let Some(id) = &continues
                    && !adopt::standing(&self.store)?.contains(id)
                {
                    return Err(
                        "The confirmation this save rested on was taken back during the session"
                            .into(),
                    );
                }
                let explanation = match (cheats_used, continues.is_some()) {
                    (true, _) => {
                        "Blue observed this confirmed game file's SRAM being written to this file during Play with cheats, after the save was backed up. These exact bytes are linked to that session and were made with cheats. Restore and save-state compatibility require separate checks."
                    }
                    (false, true) => {
                        "Blue observed this confirmed game file's SRAM being written to this file, continuing a save you confirmed as this game's. What was observed starts at your confirmation, not before it. Restore and save-state compatibility require separate checks."
                    }
                    (false, false) => {
                        "Blue observed this confirmed game file's SRAM being written to this file. These exact bytes are linked to that session. Restore and save-state compatibility require separate checks."
                    }
                };
                origins.push(SramOrigin {
                    state: OriginState::Associated,
                    session: self.session.clone(),
                    context: self.ctx.clone(),
                    explanation: explanation.into(),
                    made_with_cheats: cheats_used,
                    adopted: None,
                    continues_adopted: continues,
                    artifact,
                });
            }
            if origins.is_empty() {
                return Err(
                    "No eligible full SRAM write was observed; historical saves remain unassigned"
                        .into(),
                );
            }
            Ok(())
        })();
        if let Err(e) = result {
            // A Play with cheats session says so: its saves are not recorded
            // as made with cheats, and nothing implies they were.
            reason = Some(session_failure(cheats_used, e));
            origins.clear();
        }
        let receipt = Receipt {
            version: 1,
            session: self.session.clone(),
            context: self.ctx.clone(),
            origins,
            reason,
        };
        // A save recorded before under a context that differs in any
        // detail is recorded again as the later kind (see `store::LATER`).
        let kind = if receipt
            .origins
            .iter()
            .any(|o| self.recorded_differently.contains(&o.artifact.path))
        {
            store::LATER
        } else {
            "json"
        };
        if self
            .store
            .publish(&format!("{}.{kind}", self.session), &receipt)
            .is_ok()
        {
            let _ = fs::remove_file(self.store.root.join(format!("{}.pending", self.session)));
            // Best effort: without it the save simply cannot be confirmed.
            let _ = adopt::publish_candidate(&self.store, &self.session, &self.ctx, candidates);
        }
        REVISION.fetch_add(1, Ordering::Release);
    }
}
/// Preparation happens before the launch executor's final source/asset guards.
/// Every native launch must retain coordination even when capture is unsupported.
pub(crate) struct LaunchObservation {
    observed: Option<Prepared>,
    unobserved: Option<(store::Store, Lease)>,
    /// A Play with cheats launch (an attestation was given).
    attested: bool,
    /// Why an attested launch cannot be observed, shown to the person.
    cheat_refusal: Option<CheatTracking>,
}
/// The marker `compose_base_config` writes between the person's own settings
/// and the launch's generated ones.
const GENERATED_MARKER: &str = "# --- generated by EmuWiz for this launch only ---";

/// A Play with cheats launch's `--config` is accepted for observation only
/// when it is exactly the attested, EmuWiz-composed file inside an approved
/// launch folder; it saves to the real save folder (not beside the game) and
/// pulls in no other file; and every setting copied from the person's
/// settings is in the real settings file.
/// The settings file this launch starts RetroArch with, and it held open:
/// `None` for the real settings (plain Play), otherwise Play with cheats'
/// composed settings, stamped before and checked unchanged after
/// `attested_config` proved exactly those bytes. Anything else, more than
/// one composed file, or extended configuration is refused.
pub(super) fn launch_settings(
    arguments: &[OsString],
    scope: &Scope,
    cheats: Option<&CheatRunAttestation>,
) -> Result<Option<(Object, File)>, String> {
    // Compared as bytes, so a value that is not UTF-8 cannot hide a flag.
    if arguments.iter().any(|a| {
        let a = a.as_encoded_bytes();
        ["--appendconfig", "--subsystem"].iter().any(|flag| {
            a == flag.as_bytes()
                || a.strip_prefix(flag.as_bytes())
                    .is_some_and(|rest| rest.starts_with(b"="))
        })
    }) {
        return Err("Extended launch configuration cannot be attested".into());
    }
    let mut launch_config = None;
    for config in arguments
        .windows(2)
        .filter(|w| w[0] == "--config")
        .map(|w| Path::new(&w[1]))
    {
        if config != scope.configuration.path {
            // Only Play with cheats' own composed settings, proved to be
            // the real settings with the real save folder.
            let attestation = cheats.ok_or("Launch config differs from discovered scope")?;
            if launch_config.is_some() {
                return Err("More than one launch settings file cannot be attested".into());
            }
            let held = object(config)?;
            attested_config(config, &held.0, scope, attestation)?;
            current(&held.0)?;
            launch_config = Some(held);
        }
    }
    Ok(launch_config)
}

/// The settings file's bytes through the descriptor held since its proof:
/// one byte more than proved, so growth is seen; `object` bounded it.
pub(super) fn read_held(file: &File, proved: &Object) -> Result<Vec<u8>, String> {
    read_up_to(file, proved.stamp.size.min(MAX_FILE))
}

/// From the start of a held file, at most `limit + 1` bytes, so a file
/// longer than `limit` is seen as longer.
pub(super) fn read_up_to(file: &File, limit: u64) -> Result<Vec<u8>, String> {
    use std::os::unix::fs::FileExt;
    let want = limit as usize + 1;
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    while bytes.len() < want {
        let room = (want - bytes.len()).min(chunk.len());
        let read = file
            .read_at(&mut chunk[..room], bytes.len() as u64)
            .map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok(bytes)
}

/// The launch settings, read again through the descriptor held since their
/// proof, still have exactly the proved bytes, or (owner 2026-12-03, Option
/// B) RetroArch's own save-on-exit rewrite left every provenance-critical
/// setting with the same meaning (see `settings_check`).
/// `defaults` are the selected installation's own settings values, as
/// known at launch (see `defaults_probe`).
pub(super) fn unchanged_since_launch(
    file: &File,
    proved: &Object,
    launch: &[u8],
    home: Option<&Path>,
    defaults: Option<&super::settings_check::Defaults>,
) -> Result<(), String> {
    // The whole file as it is now, not just the proved length: RetroArch's
    // rewrite may be longer, and nothing past the old length may go unread.
    let now = read_up_to(file, MAX_FILE)?;
    if now.len() as u64 > MAX_FILE {
        return Err(
            "Launch settings grew past the size limit during the session; no new provenance".into(),
        );
    }
    if sha(&now) == proved.sha256 {
        return Ok(());
    }
    super::settings_check::equivalent(launch, &now, home, defaults).map_err(|why| {
        format!("Launch settings changed during the session ({why}); no new provenance")
    })
}

pub(super) fn attested_config(
    config: &Path,
    held: &Object,
    scope: &Scope,
    attestation: &CheatRunAttestation,
) -> Result<(), String> {
    let refuse = |why: &str| Err(format!("Cheat launch settings not attested: {why}"));
    if config != attestation.composed_config {
        return refuse("not the attested settings file");
    }
    let real = |p: &Path| fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()));
    let root = real(&attestation.launch_root)?;
    let approved = crate::launch::retroarch_resource_projection::approved_retroarch_launch_roots();
    if !approved
        .iter()
        .filter_map(|a| fs::canonicalize(a).ok())
        .any(|a| root != a && root.starts_with(&a))
    {
        return refuse("outside EmuWiz's launch folders");
    }
    if !real(config)?.starts_with(&root)
        || fs::symlink_metadata(config)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
    {
        return refuse("outside its launch folder");
    }
    let read = |p: &Path| -> Result<String, String> {
        use std::io::Read;
        let mut text = String::new();
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(p)
            .and_then(|f| f.take(1 << 20).read_to_string(&mut text))
            .map_err(|e| format!("{}: {e}", p.display()))?;
        Ok(text)
    };
    let composed = read(config)?;
    // The bytes checked here are the bytes the launch holds (and the
    // observer is held to), whatever a path component did meanwhile.
    if sha(composed.as_bytes()) != held.sha256 {
        return refuse("it changed while it was checked");
    }
    let (seed, generated) = composed
        .split_once(GENERATED_MARKER)
        .ok_or("Cheat launch settings not attested: not composed by EmuWiz")?;
    let value = |key: &str| {
        composed
            .lines()
            .filter_map(|l| l.trim().split_once('='))
            .filter(|(k, _)| k.trim() == key)
            .map(|(_, v)| v.trim().trim_matches('"').to_string())
            .next_back()
    };
    if composed
        .lines()
        .any(|l| l.trim().starts_with("#include") || l.trim().starts_with("#reference"))
    {
        return refuse("it includes other settings files");
    }
    if value("savefile_directory").as_deref().map(Path::new) != Some(scope.saves.as_path())
        || !generated.contains("savefile_directory")
    {
        return refuse("it does not save to the real save folder");
    }
    if value("savefiles_in_content_dir")
        .is_some_and(|v| !matches!(v.to_ascii_lowercase().as_str(), "false" | "0"))
    {
        return refuse("it keeps saves beside the game");
    }
    let real_settings = read(&scope.configuration.path)?;
    if sha(real_settings.as_bytes()) != scope.configuration.sha256 {
        return refuse("the real settings changed while they were compared");
    }
    let real_lines: BTreeSet<&str> = real_settings.lines().map(str::trim_end).collect();
    if let Some(line) = seed
        .lines()
        .map(str::trim_end)
        .find(|l| !l.trim().is_empty() && !real_lines.contains(l))
    {
        let key = line.split('=').next().unwrap_or("").trim();
        return refuse(&format!("`{key}` is not as in the real settings"));
    }
    Ok(())
}

/// Every pre-cheat snapshot the attestation names still exists, verifies,
/// was kept for this game, and (for a battery save) was kept from the save
/// folder this run wrote to.
pub(super) fn pre_cheat_backups_hold(
    root: &Path,
    attestation: &CheatRunAttestation,
    saves: &Path,
) -> Result<(), String> {
    let identity = format!("LooseRomSha256:{}", attestation.game_sha256);
    let listing = crate::save_snapshots::history::list_snapshots(root);
    for id in &attestation.pre_cheat_snapshots {
        let ok = listing.snapshots.iter().any(|s| {
            &s.manifest.snapshot_id == id
                && crate::save_library::pre_cheat::is_pre_cheat(s)
                && (s.manifest.artifact_type != crate::save_snapshots::SaveArtifactType::Sram
                    || kept_inside(&s.manifest.original_save_path, saves))
                && s.manifest
                    .game_identity
                    .as_deref()
                    .is_some_and(|g| g.eq_ignore_ascii_case(&identity))
                && crate::save_snapshots::verify_snapshot(s).is_ok()
        });
        if !ok {
            return Err(format!(
                "The backup {id} taken before cheats is missing or no longer verifies; no new provenance"
            ));
        }
    }
    Ok(())
}

/// `save` lies strictly inside the save folder `saves`, directly or in a
/// subfolder such as RetroArch's per-core `saves/Gambatte/`, which capture
/// also observes. Paths with `..` components are never inside.
pub(super) fn kept_inside(save: &Path, saves: &Path) -> bool {
    use std::path::Component;
    save.is_absolute()
        && save != saves
        && save.starts_with(saves)
        && save
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

/// Owner 2026-12-03: the only thing wrong was that the game read a save no
/// record names at all, for any game: a save made before tracking. An
/// expected limitation, said once per game, not a failure each session. A
/// recorded save that changed, one recorded for another game, or any other
/// problem anywhere in the session is not this and stays a failure (Codex on
/// #728: the whole session is observed before deciding).
pub(super) fn made_before_tracking(t: &protocol::Transcript, claimed: &BTreeSet<PathBuf>) -> bool {
    !t.unrecorded().is_empty()
        && t.complete_but_unrecorded()
        && t.unrecorded().iter().all(|p| !claimed.contains(p))
}

/// S4 (owner 2026-12-04): the only thing wrong was that the game read saves
/// recorded for this same game (and for no other) whose records are no
/// longer current: a setting that decides save provenance, the core or
/// RetroArch changed since. Tracking lapsed; the person can confirm the save
/// to track it again (see `adopt`). A save recorded for another game, or
/// any other problem in the session, is not this.
pub(super) fn tracking_lapsed(
    t: &protocol::Transcript,
    claimed: &BTreeSet<PathBuf>,
    other_games: &BTreeSet<PathBuf>,
    same_context: &BTreeSet<PathBuf>,
) -> bool {
    !t.unrecorded().is_empty()
        && t.complete_but_unrecorded()
        && t.unrecorded().iter().any(|p| claimed.contains(p))
        && t.unrecorded().iter().all(|p| !other_games.contains(p))
        // A save recorded under these very settings, core and RetroArch
        // whose bytes are no longer the recorded ones was changed by
        // something else: that stays a failure, not a lapse.
        && t.unrecorded().iter().all(|p| !same_context.contains(p))
}

/// Why a finished session recorded no origin. For Play with cheats it says
/// that tracking could not be verified; the reason is kept in the session's
/// receipt, which the Saves page lists as a warning for as long as it exists.
pub(super) fn session_failure(cheat_run: bool, reason: String) -> String {
    if cheat_run && reason == super::SAVE_MADE_BEFORE_TRACKING {
        super::CHEAT_TRACKING_BEFORE_TRACKING.into()
    } else if cheat_run {
        format!("{}{reason}", super::CHEAT_TRACKING_UNVERIFIED)
    } else {
        reason
    }
}

/// What a launch reports about cheat-save tracking: `None` for plain Play;
/// for Play with cheats, `Ok` only when the session is observed, otherwise
/// the reason, which always says tracking could not be verified.
pub(super) fn cheat_tracking(
    attested: bool,
    refusal: Option<&CheatTracking>,
    observed: bool,
) -> Option<CheatTracking> {
    attested.then(|| match (refusal, observed) {
        (Some(refused), _) => refused.clone(),
        (None, true) => CheatTracking::Verified,
        (None, false) => CheatTracking::Failed(format!(
            "{}the save observer could not be attached",
            super::CHEAT_TRACKING_UNVERIFIED
        )),
    })
}

/// The arguments RetroArch itself receives: all of them for a native
/// launch; for a Flatpak launch those after `run [--filesystem=...]
/// org.libretro.RetroArch`, the only shape EmuWiz plans (anything else is
/// refused).
pub(super) fn retroarch_arguments(
    profile: ProfileRef,
    arguments: &[OsString],
) -> Result<&[OsString], String> {
    if profile.profile_kind != ProfileKind::Flatpak {
        return Ok(arguments);
    }
    let (_, rest) = flatpak_options(arguments)?;
    Ok(rest)
}

/// A planned `flatpak run` command split into its `--filesystem=` options
/// (`:ro` kept) and what follows the application id.
fn flatpak_options(arguments: &[OsString]) -> Result<(Vec<&str>, &[OsString]), String> {
    let refused = || "The Flatpak RetroArch command is not the one EmuWiz planned".to_string();
    let at = arguments
        .iter()
        .position(|a| a == FLATPAK_APP_ID)
        .ok_or_else(refused)?;
    if arguments.first().is_none_or(|first| first != "run") {
        return Err(refused());
    }
    let options = arguments[1..at]
        .iter()
        .map(|o| {
            o.to_str()
                .and_then(|t| t.strip_prefix("--filesystem="))
                .ok_or_else(refused)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((options, &arguments[at + 1..]))
}

/// A Flatpak RetroArch sees its own data folder (`~/.var/app/<app id>`, the
/// one holding its settings) and the folders its command grants at the same
/// paths as the host. The observer compares the paths RetroArch opens with
/// the settings file, save folder and core proved here, so each must be one
/// of those: the settings inside the data folder (a launch with cheats has its
/// own, in a folder granted read-write), the core inside it or a
/// granted folder, the save folder inside it or a folder granted read-write.
pub(super) fn sandbox_sees_the_same_paths(
    scope: &Scope,
    launch_config: Option<&Path>,
    arguments: &[OsString],
) -> Result<(), String> {
    let settings = &scope.configuration.path;
    let data = settings
        .ancestors()
        .nth(3)
        .filter(|data| {
            settings.ends_with(
                Path::new(".var/app")
                    .join(FLATPAK_APP_ID)
                    .join("config/retroarch/retroarch.cfg"),
            ) && data.ends_with(Path::new(".var/app").join(FLATPAK_APP_ID))
        })
        .ok_or("The Flatpak RetroArch's settings are not in its own data folder")?;
    let (options, _) = flatpak_options(arguments)?;
    let granted = |path: &Path, writable: bool| {
        options.iter().any(|option| {
            let (folder, read_only) = match option.strip_suffix(":ro") {
                Some(folder) => (folder, true),
                None => (*option, false),
            };
            path.starts_with(folder) && (!writable || !read_only)
        })
    };
    if !scope.selected_core.starts_with(data) && !granted(&scope.selected_core, false) {
        return Err(
            "The Flatpak RetroArch's core is not at the same place inside its sandbox".into(),
        );
    }
    if launch_config.is_some_and(|config| !granted(config, true)) {
        return Err(
            "The launch's own settings are not at the same place inside the Flatpak RetroArch's sandbox"
                .into(),
        );
    }
    if !scope.saves.starts_with(data) && !granted(&scope.saves, true) {
        return Err(
            "The Flatpak RetroArch's save folder is not at the same place inside its sandbox"
                .into(),
        );
    }
    Ok(())
}

/// Why observation does not apply to a launch at all, as opposed to failing.
const UNSUPPORTED_LAUNCH: &str = "Automatic SRAM observation is not supported for this launch";

/// The game a launch plays, as tracking records it: the verified bytes of
/// the file tracking identifies ([`game_source`]): the file's own, or (S6)
/// the one ROM's inside a ZIP, with the ZIP as `container`. Also the file,
/// held open for the session. `inspect` is the catalogue's identity check.
pub(super) fn cartridge_of(
    selection: &crate::launch::RetroArchCommandSelection,
    inspect: impl Fn(&Path, Option<&str>) -> crate::game_identity::GameIdentityReport,
) -> Result<
    (
        Object,
        Option<Object>,
        crate::game_identity::IdentityEvidence,
        File,
    ),
    String,
> {
    let game_path = game_source(selection);
    // A game reached through a library link is identified through the
    // library's own link roots (AUTODAT's scan_links), which this build
    // does not have yet: until then it is not tracked, and says so.
    if fs::symlink_metadata(game_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("Games reached through a library link are not tracked yet".into());
    }
    let report = inspect(game_path, Some(&selection.platform_id));
    let game = report
        .evidence
        .iter()
        .find(|e| {
            e.kind == crate::game_identity::IdentityKind::LooseRomSha256
                && e.status == crate::game_identity::IdentityStatus::Verified
        })
        .ok_or("The game file could not be confirmed again just now")?
        .clone();
    let (file, rom) = game_object(game_path)?;
    // The verified bytes are the file's own, or (S6) those of the one
    // ROM inside a ZIP, which RetroArch (or EmuWiz's per-launch copy)
    // hands to the core.
    let (cartridge, container) = match game.value.as_ref() {
        Some(verified) if *verified == file.sha256 => (file, None),
        Some(verified)
            if report.format
                == crate::game_identity::IdentityImageFormat::ZipContainingCartridgeRom
                && game.provenance.member_path.is_some() =>
        {
            (
                Object {
                    sha256: verified.clone(),
                    ..file.clone()
                },
                Some(file),
            )
        }
        _ => return Err("Cartridge changed during observation preparation".into()),
    };
    // Played from EmuWiz's per-launch copy: RetroArch plays the copy, so its
    // bytes must be the verified ROM's, or the save would be recorded against
    // a game that was not played (a ZIP replaced after staging).
    if game_path != selection.content_path.as_path() {
        let (played, _) = object(&selection.content_path)?;
        if !played.sha256.eq_ignore_ascii_case(&cartridge.sha256) {
            return Err("The game copy RetroArch plays is not the verified game".into());
        }
    }
    Ok((cartridge, container, game, rom))
}

/// The game file tracking identifies: the library's ZIP when RetroArch is
/// given EmuWiz's per-launch copy of its one ROM (a new temporary path every
/// launch, removed at exit, so a record bound to it could never be matched
/// again: C2 acceptance 2026-12-06, every zipped NES game), else the file
/// RetroArch is given. Only a copy inside EmuWiz's own staging folder counts.
pub(super) fn game_source(selection: &crate::launch::RetroArchCommandSelection) -> &Path {
    match &selection.staged_from {
        Some(zip) if crate::zip_cartridge_stage::is_staged_copy(&selection.content_path) => zip,
        _ => &selection.content_path,
    }
}

/// The observer folder's name starts with this.
const OBSERVER_DIR_PREFIX: &str = "emuwiz-sram-observer-";

/// Observer folders an EmuWiz that was closed mid-play left in `tmp`. The
/// folder holds only EmuWiz's own copy of the observer library (the
/// emulator talks to EmuWiz over a descriptor, never through files here), so
/// nothing of the player's can lie in it: a folder with anything else in it
/// is never removed, only named in the log. The folder does not record which
/// EmuWiz made it, so only this user's own real folders older than `min_age`
/// (pass something no play session reaches) that no running process has
/// mapped go; when this user's own process list cannot be read, nothing
/// goes. Off the window thread, once per start. Returns how many went.
pub fn sweep_stale_observer_folders(tmp: &Path, min_age: std::time::Duration) -> usize {
    sweep_stale_observer_folders_with(tmp, min_age, Path::new("/proc"))
}

/// [`sweep_stale_observer_folders`] with the process list read from
/// `proc_root` (the system's `/proc`; tests pass a made-up one, so the result
/// does not depend on what else runs on the machine).
pub(crate) fn sweep_stale_observer_folders_with(
    tmp: &Path,
    min_age: std::time::Duration,
    proc_root: &Path,
) -> usize {
    use std::os::unix::fs::MetadataExt;
    let me = unsafe { libc::geteuid() };
    let Ok(entries) = fs::read_dir(tmp) else {
        return 0;
    };
    let candidates: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(OBSERVER_DIR_PREFIX))
        })
        .map(|entry| entry.path())
        .filter(|path| {
            let Ok(meta) = fs::symlink_metadata(path) else {
                return false;
            };
            meta.is_dir()
                && !meta.file_type().is_symlink()
                && meta.uid() == me
                && meta
                    .modified()
                    .ok()
                    .and_then(|at| at.elapsed().ok())
                    .is_some_and(|age| age >= min_age)
        })
        .filter(|path| {
            // Only what EmuWiz put there: the one library file.
            let names: Vec<_> = fs::read_dir(path)
                .map(|it| it.filter_map(Result::ok).map(|e| e.file_name()).collect())
                .unwrap_or_default();
            let ours = names.len() == 1 && names[0] == "observer.so";
            if !ours {
                log::warn!(
                    "An old observer folder holds more than EmuWiz's library and is left as it is: {}",
                    path.display()
                );
            }
            ours
        })
        .collect();
    if candidates.is_empty() {
        return 0;
    }
    let Some(maps) = running_maps(proc_root, me) else {
        return 0;
    };
    let mut removed = 0;
    for path in candidates {
        let in_use = maps.contains(path.to_string_lossy().as_ref());
        if !in_use && fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Every running process's map under `proc_root`, or none when one of this
/// user's live processes cannot be read: a mapped observer means a running
/// emulator uses it, and one that cannot be looked at is unknown, so then
/// nothing goes (other users' processes cannot open this user's private
/// folder). A process that has ended (gone, or a zombie waiting to be
/// reaped) uses no file and is passed over.
fn running_maps(proc_root: &Path, me: u32) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let procs = fs::read_dir(proc_root).ok()?;
    let mut maps = String::new();
    for proc in procs.filter_map(Result::ok) {
        let numeric = proc
            .file_name()
            .to_str()
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
        if !numeric {
            continue;
        }
        match fs::read_to_string(proc.path().join("maps")) {
            Ok(text) => maps.push_str(&text),
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ESRCH)
                    || has_ended(&proc.path()) => {}
            Err(_) => {
                if fs::metadata(proc.path()).is_ok_and(|meta| meta.uid() == me) {
                    return None;
                }
            }
        }
    }
    Some(maps)
}

/// Whether the process at `proc` (a `/proc/<pid>` folder) has ended: its
/// state is Z (zombie) or X (dead), or it is gone.
fn has_ended(proc: &Path) -> bool {
    match fs::read_to_string(proc.join("stat")) {
        // The state is the first field after the name, which ends at the
        // last ")" (a name may hold spaces and brackets).
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .is_some_and(|state| state == "Z" || state == "X"),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Whether save observation exists for this launch at all (owner scope):
/// see [`observation_applies`]. Everything else is unsupported, not failed.
#[must_use]
pub(crate) fn observation_supported(command: &RetroArchCommand) -> bool {
    !OBSERVER.is_empty()
        && observation_applies(
            command.selection.profile.profile_kind,
            command.selection.profile.scope,
            &core_identity(
                &command.selection.core_library,
                &command.selection.core_stem,
            ),
            &command.selection.platform_id,
        )
}

/// The RetroArch cores whose battery save EmuWiz tracks, each with the
/// systems it is tracked for (S6, owner 2026-12-04). All of them save one
/// whole file through libretro's SAVE_RAM, which is what the observer
/// watches. A row is listed only once a real RetroArch session with that
/// core has passed acceptance: in-game progress saved, tracked, restored and
/// loaded again (owner 2026-12-06).
///
/// A core is named by its real file ([`super::core_identity`]): a
/// `nestopia_libretro.so` that links to Mesen is tracked as `mesen`.
pub(super) const TRACKED: &[(&str, &[&str])] = &[
    ("gambatte", &["Game Boy", "Game Boy Color"]),
    // CANDIDATES for the acceptance build only; each row stays only if its
    // real run passes.
    ("nestopia", &["NES"]),
    ("mesen", &["NES"]),
    ("snes9x", &["SNES"]),
    ("mgba", &["Game Boy Advance"]),
    ("genesis_plus_gx", &["MegaDrive"]),
];

/// Native RetroArch, or the user's own Flatpak RetroArch, in the person's own
/// profile, with a core and system listed in [`TRACKED`]: the only launches
/// observed.
#[must_use]
pub(super) fn observation_applies(
    kind: ProfileKind,
    scope: ProfileScope,
    core_stem: &str,
    platform_id: &str,
) -> bool {
    matches!(kind, ProfileKind::Native | ProfileKind::Flatpak)
        && scope == ProfileScope::User
        && TRACKED
            .iter()
            .any(|(core, platforms)| *core == core_stem && platforms.contains(&platform_id))
}

/// A Play with cheats launch's tracking outcome when it cannot be observed:
/// where observation does not exist it is information (`Unsupported`); where
/// it does, any reason is a failure.
#[must_use]
pub(crate) fn not_observed(supported: bool, reason: &str) -> CheatTracking {
    if supported {
        CheatTracking::Failed(format!("{}{reason}", super::CHEAT_TRACKING_UNVERIFIED))
    } else {
        CheatTracking::Unsupported(super::CHEAT_TRACKING_UNSUPPORTED.into())
    }
}

/// Prepares observation of a native RetroArch launch; `cheats` is a Play
/// with cheats launch's attestation (None for plain Play).
#[cfg(target_os = "linux")]
pub(crate) fn prepare_attested(
    command: &RetroArchCommand,
    cheats: Option<&CheatRunAttestation>,
) -> std::io::Result<LaunchObservation> {
    match Prepared::new(command, cheats) {
        Ok(observed) => Ok(LaunchObservation {
            observed: Some(observed),
            unobserved: None,
            attested: cheats.is_some(),
            cheat_refusal: None,
        }),
        Err(reason) => {
            let refusal = cheats.map(|_| not_observed(observation_supported(command), &reason));
            super::diagnostic(match &refusal {
                Some(CheatTracking::Failed(why) | CheatTracking::Unsupported(why)) => why.clone(),
                _ => reason,
            });
            // Every launch of an installation that can be observed keeps the
            // session coordination, observed or not.
            let unobserved = if matches!(
                command.selection.profile.profile_kind,
                ProfileKind::Native | ProfileKind::Flatpak
            ) && command.selection.profile.scope == ProfileScope::User
            {
                let result = (|| -> Result<_, String> {
                    let store = store::Store::open(&catalogue_root()?, true)?;
                    let lease = Lease::register(&store.root, &store::session_id()?)?;
                    Ok((store, lease))
                })();
                Some(result.map_err(|e|std::io::Error::other(format!("Native save-session coordination unavailable; launch refused to avoid an untracked session: {e}")))?)
            } else {
                None
            };
            Ok(LaunchObservation {
                observed: None,
                unobserved,
                attested: cheats.is_some(),
                cheat_refusal: refusal,
            })
        }
    }
}
#[cfg(not(target_os = "linux"))]
pub(crate) fn prepare_attested(
    command: &RetroArchCommand,
    cheats: Option<&CheatRunAttestation>,
) -> std::io::Result<LaunchObservation> {
    let _ = command;
    Ok(LaunchObservation {
        observed: None,
        unobserved: None,
        attested: cheats.is_some(),
        cheat_refusal: cheats
            .map(|_| CheatTracking::Unsupported(super::CHEAT_TRACKING_UNSUPPORTED.into())),
    })
}
impl LaunchObservation {
    /// Starts the process. The second value is, for a Play with cheats
    /// launch only, whether this session is being observed so that its saves
    /// can be recorded as made with cheats, or why not; `None` for plain Play.
    pub(crate) fn spawn(
        self,
        prepared: &PreparedProcessCommand,
        capture: process_spawn::OutputCapture,
    ) -> std::io::Result<(WatchedProcess, Option<CheatTracking>)> {
        let tracking =
            |observed: bool| cheat_tracking(self.attested, self.cheat_refusal.as_ref(), observed);
        #[cfg(target_os = "linux")]
        {
            let tracking_refused = tracking(false);
            let tracking_observed = tracking(true);
            match self.observed {
                Some(observation) => {
                    spawn_observed(observation, prepared, capture).map(|(watched, observed)| {
                        (
                            watched,
                            if observed {
                                tracking_observed
                            } else {
                                tracking_refused
                            },
                        )
                    })
                }
                None => spawn_unobserved(self.unobserved, prepared, capture)
                    .map(|watched| (watched, tracking_refused)),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let tracking = tracking(false);
            process_spawn::spawn_watched_process_captured(prepared, capture)
                .map(|watched| (watched, tracking))
        }
    }
}
#[cfg(target_os = "linux")]
fn spawn_observed(
    observation: Prepared,
    prepared: &PreparedProcessCommand,
    capture: process_spawn::OutputCapture,
) -> std::io::Result<(WatchedProcess, bool)> {
    let (parent, child) = protocol::observer_pair()?;
    let child: File = OwnedFd::from(child).into();
    let mut cookie = 0u64;
    let mut len = std::mem::size_of::<u64>() as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            child.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_COOKIE,
            (&mut cookie as *mut u64).cast(),
            &mut len,
        )
    } < 0
    {
        super::diagnostic(
            "Native socket identity unavailable; automatic SRAM capture disabled".into(),
        );
        let Prepared { store, lease, .. } = observation;
        return spawn_unobserved(Some((store, lease)), prepared, capture)
            .map(|watched| (watched, false));
    }
    let environment: Vec<(OsString, OsString)> = vec![
        (
            "LD_PRELOAD".into(),
            observation.library.clone().into_os_string(),
        ),
        (
            "EMUWIZ_SRAM_OBSERVER_FD".into(),
            child.as_raw_fd().to_string().into(),
        ),
        ("EMUWIZ_SRAM_COOKIE".into(), cookie.to_string().into()),
        (
            "EMUWIZ_SRAM_ROOT".into(),
            observation.ctx.scope.saves.clone().into_os_string(),
        ),
        (
            "EMUWIZ_SRAM_CONFIG".into(),
            observation.launch_config.path.clone().into_os_string(),
        ),
        (
            "EMUWIZ_SRAM_CORE".into(),
            observation.ctx.core.path.clone().into_os_string(),
        ),
    ];
    // A Flatpak RetroArch gets the observer through `flatpak run` options:
    // its variables as `--env=` (`flatpak` itself is started without them,
    // so the observer never loads into it) and the observer's own folder
    // shown read-only. Messages then come from a descendant in its sandbox.
    let flatpak = observation.profile.profile_kind == ProfileKind::Flatpak;
    let (environment, sandboxed, launcher) = if flatpak {
        let folder = observation
            .library
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        match crate::launch::retroarch_command::flatpak_arguments_with_observer(
            &prepared.arguments,
            &folder,
            &environment,
        ) {
            Ok(arguments) => (
                Vec::new(),
                Some(PreparedProcessCommand {
                    executable: prepared.executable.clone(),
                    arguments,
                    working_directory: prepared.working_directory.clone(),
                }),
                protocol::Launcher::Sandboxed,
            ),
            Err(why) => {
                super::diagnostic(format!(
                    "The Flatpak RetroArch cannot be observed ({why}); automatic SRAM capture disabled"
                ));
                let Prepared { store, lease, .. } = observation;
                return spawn_unobserved(Some((store, lease)), prepared, capture)
                    .map(|watched| (watched, false));
            }
        }
    } else {
        (environment, None, protocol::Launcher::Direct)
    };
    let prepared = sandboxed.as_ref().unwrap_or(prepared);
    let pid = Arc::new(AtomicU32::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (send, receive) = std::sync::mpsc::channel();
    let reader_pid = pid.clone();
    let reader_stop = stop.clone();
    let ctx = observation.ctx.clone();
    let config_stamp = observation.launch_config.stamp.clone();
    let eligible = observation.eligible.clone();
    let lease_copy = observation.lease.file.try_clone()?;
    std::thread::Builder::new()
        .name("sram-origin-observer".into())
        .spawn(move || {
            let result = protocol::read(
                parent,
                ctx,
                &config_stamp,
                eligible,
                reader_pid,
                reader_stop,
                launcher,
            );
            let _ = send.send(result);
        })?;
    let failure_stop = stop.clone();
    let result = process_spawn::spawn_watched_process_observed(
        prepared,
        &environment,
        &[&child, &lease_copy],
        move |n| pid.store(n, Ordering::Release),
        move |report| {
            let result = receive
                .recv_timeout(Duration::from_secs(2))
                .map_err(|_| "Observer stream did not finish with the emulator".into());
            stop.store(true, Ordering::Release);
            observation.finish(report, result);
        },
        capture,
    );
    if result.is_err() {
        failure_stop.store(true, Ordering::Release);
    }
    result.map(|watched| (watched, true))
}
#[cfg(target_os = "linux")]
fn spawn_unobserved(
    ownership: Option<(store::Store, Lease)>,
    prepared: &PreparedProcessCommand,
    capture: process_spawn::OutputCapture,
) -> std::io::Result<WatchedProcess> {
    if let Some((store, lease)) = ownership {
        let file = lease.file.try_clone()?;
        return process_spawn::spawn_watched_process_observed(
            prepared,
            &[],
            &[&file],
            |_| {},
            move |_| {
                drop(lease);
                drop(store);
                REVISION.fetch_add(1, Ordering::Release);
            },
            capture,
        );
    }
    process_spawn::spawn_watched_process_captured(prepared, capture)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    // Other libtest threads can fork between a local close and the next lease
    // registration. CLOEXEC closes those accidental copies only at exec. Run
    // these close/reap assertions after exec in a single-test process, without
    // changing the production rule that any live inherited lease is tainted.
    fn in_lease_test_process(name: &str) -> bool {
        const CHILD: &str = "EMUWIZ_SRAM_LEASE_TEST_CHILD";
        let name = format!("sram_provenance::capture::tests::{name}");
        if std::env::var(CHILD).ok().as_deref() == Some(name.as_str()) {
            return true;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &name,
                "--nocapture",
                "--test-threads=1",
                "--color",
                "never",
            ])
            .env(CHILD, &name)
            .output()
            .unwrap();
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed;"),
            "{name}:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    #[test]
    fn inherited_lease_stays_visible_after_parent_completion() {
        if !in_lease_test_process("inherited_lease_stays_visible_after_parent_completion") {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let store = store::Store::open(&t.path().join("origins"), true).unwrap();
        let first = Lease::register(&store.root, "first").unwrap();
        let inherited = first.file.try_clone().unwrap();
        drop(first);
        let second = Lease::register(&store.root, "second").unwrap();
        assert!(
            !second.untainted(),
            "live inherited ownership must remain discoverable"
        );
        drop(second);
        drop(inherited);
        let third = Lease::register(&store.root, "third").unwrap();
        assert!(third.untainted());
    }
    #[test]
    fn concurrent_sessions_are_tainted_and_leases_remain_pinned() {
        if !in_lease_test_process("concurrent_sessions_are_tainted_and_leases_remain_pinned") {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let store = store::Store::open(&t.path().join("origins"), true).unwrap();
        let first = Lease::register(&store.root, "first").unwrap();
        assert!(first.untainted());
        let second = Lease::register(&store.root, "second").unwrap();
        assert!(!first.untainted());
        assert!(!second.untainted());
        drop(first);
        drop(second);
        let third = Lease::register(&store.root, "third").unwrap();
        assert!(third.untainted());
    }

    #[test]
    fn forked_pre_exec_holder_keeps_lease_tainted_until_exec() {
        use std::os::unix::process::CommandExt;
        if !in_lease_test_process("forked_pre_exec_holder_keeps_lease_tainted_until_exec") {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let store = store::Store::open(&t.path().join("origins"), true).unwrap();
        let first = Lease::register(&store.root, "first").unwrap();
        let (parent, child) = UnixStream::pair().unwrap();
        let fork = std::thread::spawn(move || {
            let fd = child.as_raw_fd();
            let mut command = std::process::Command::new("/bin/true");
            // SAFETY: the fork child uses only async-signal-safe libc calls
            // until exec. The socket handshake holds a deterministic pre-exec
            // window; the alarm bounds failures without timing the assertion.
            unsafe {
                command.pre_exec(move || {
                    libc::alarm(10);
                    let ready = [1u8];
                    if libc::write(fd, ready.as_ptr().cast(), 1) != 1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    let mut release = [0u8];
                    if libc::read(fd, release.as_mut_ptr().cast(), 1) != 1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::alarm(0);
                    Ok(())
                });
            }
            let result = command.spawn().and_then(|mut process| process.wait());
            drop(child);
            result
        });
        // Release the child even if an assertion unwinds, so a failed safety
        // regression never leaves a deliberately blocked fork behind.
        struct Release(UnixStream);
        impl Drop for Release {
            fn drop(&mut self) {
                let _ = self.0.write_all(&[1]);
            }
        }
        let mut release = Release(parent);
        let mut ready_fd = libc::pollfd {
            fd: release.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // The only reader owns this socket; once ready, read_exact cannot
        // wait for another consumer. Bound the handshake, not lease cleanup.
        assert_eq!(unsafe { libc::poll(&mut ready_fd, 1, 10_000) }, 1);
        let mut ready = [0u8];
        release.0.read_exact(&mut ready).unwrap();
        assert_eq!(ready, [1]);
        drop(first);
        let second = Lease::register(&store.root, "second").unwrap();
        assert!(
            !second.untainted(),
            "a fork-inherited CLOEXEC lease is still live before exec"
        );
        drop(second);
        drop(release);
        assert!(fork.join().unwrap().unwrap().success());
        let third = Lease::register(&store.root, "third").unwrap();
        assert!(third.untainted(), "exec/exit released the inherited lease");
    }
}
