//! Amstrad CPC `.dsk`/`.cdt` launch through Core's native Caprice32
//! disposable session.
//!
//! Core owns the setup file, every check and the sandboxed process
//! (`archivefs_core::launch::caprice32_setup`). This module only offers the
//! request, shows the setup the user must complete, and reports what the
//! process and its temporary workspace did.
//!
//! Native Caprice32 is an OPT-IN route beside RetroArch's Caprice32 (cap32)
//! core, which stays the automatic route for CPC games and keeps each game's
//! saves with its copy. Native Caprice32 only ever starts a temporary session
//! for a game with a catalogue-verified Amstrad CPC identity.

use super::*;
use archivefs_core::dat::tosec_disk_identity::TosecDiskPlatform;
use archivefs_core::launch::LaunchWarningKind;
use archivefs_core::launch::caprice32::{
    Caprice32Autostart, Caprice32Machine, DISPOSABLE_SESSION_WARNING,
};
use archivefs_core::launch::caprice32_setup::{
    Caprice32Paths, Caprice32Resolution, Caprice32Setup, LaunchedCaprice32, VerifiedCpcIdentity,
    is_identity_key, launch_selected_cpc, load_setup, media_format_for, resolve_setup, save_setup,
};
use archivefs_core::launch::process_spawn::CapturedFileIdentity;
use archivefs_core::launch::safe_launch_sandbox::{CleanupOutcome, SandboxManager};
use std::time::Duration;

pub(crate) const ADAPTER_KEY: &str = "caprice32";
const PLATFORM_ID: &str = "Amstrad CPC";

/// Shown wherever native Caprice32 Play is offered.
pub(crate) const LIMITATION: &str = "TOSEC catalogue-verified Amstrad CPC disk or tape, started in native Caprice32 as a temporary session. Caprice32 is only started; EmuWiz cannot confirm the game runs.";
/// Measured (Caprice32 4.6.0): a changed disk is written to its file only by
/// the F1 menu's Save. EmuWiz starts Caprice32 on the game's kept working
/// disk and opens that dialog in its folder.
pub(crate) const SAVE_CAVEAT: &str = "Caprice32 does not write a game's saves to the disk file by itself. EmuWiz gives it a working disk it keeps for this game; your original file is never changed.";
/// The step only the player can do, in Caprice32's own words. Shown strongly
/// on a disk game's page and while it runs.
pub(crate) const MANUAL_SAVE: &str = "To keep what the game saved, save the disk yourself before closing Caprice32: press F1, choose Load/Save, then Save, Drive A, select disk.dsk and confirm. EmuWiz keeps that disk for next time. Without this step Caprice32 discards the game's disk changes when it closes.";

/// Whether the game is a disk (kept working disk) rather than a tape.
pub(super) fn is_disk(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("dsk"))
}
/// Shown before launch: the start command comes from the disk, or the user types it.
pub(crate) const START_CAVEAT: &str = "EmuWiz types the RUN command it finds in the disk's own directory. If it finds none (always for tapes), Caprice32 waits at the BASIC prompt: type RUN\"name for a disk, or |TAPE then RUN\" for a tape.";
pub(crate) const FIRMWARE_CAVEAT: &str = "The CPC system ROMs in Caprice32's rom folder are present, but EmuWiz cannot verify their contents.";
/// Why this route never replaces RetroArch's cap32 route.
pub(crate) const RETROARCH_NOTE: &str = "RetroArch's Caprice32 core stays the usual way to play CPC games and keeps their saves; choose native Caprice32 here only when you want it.";

// The bounded background check is shared with the Atari800 setup: one generic
// type, and each page owns its own instance, so neither sees the other's state.
use super::atari800::resolver;
#[cfg(not(test))]
use resolver::AsyncResolver;
use resolver::Snapshot;

type Resolved = Result<(Caprice32Setup, Caprice32Resolution), String>;

/// One answer is reused for this long while a page redraws.
const RESOLUTION_TTL: Duration = Duration::from_secs(2);
#[cfg(not(test))]
const RESOLUTION_STALL: Duration = Duration::from_secs(3);
#[cfg(not(test))]
const RESOLUTION_RETRY: Duration = Duration::from_secs(15);
#[cfg(not(test))]
const RESOLUTION_WORKERS: usize = 3;

#[cfg(not(test))]
static RESOLVER: std::sync::LazyLock<AsyncResolver<Resolved>> = std::sync::LazyLock::new(|| {
    AsyncResolver::new(
        RESOLUTION_TTL,
        RESOLUTION_STALL,
        RESOLUTION_RETRY,
        RESOLUTION_WORKERS,
    )
});

pub(crate) const CHECKING: &str = "Checking your Caprice32 setup…";
const UNAVAILABLE: &str = "Your Caprice32 setup cannot be checked right now: the folder holding its program or ROMs is not responding. EmuWiz keeps trying and starts nothing until the check completes.";

fn path_env() -> Option<std::ffi::OsString> {
    #[cfg(not(test))]
    {
        std::env::var_os("PATH")
    }
    #[cfg(test)]
    {
        None
    }
}

fn resolve_from(paths: &Caprice32Paths) -> Resolved {
    let setup = load_setup(&paths.setup_file)?;
    let resolution = resolve_setup(&setup, path_env().as_deref());
    Ok((setup, resolution))
}

#[cfg(not(test))]
pub(crate) fn current() -> Snapshot<Resolved> {
    RESOLVER.snapshot(|| environment_paths().and_then(|paths| resolve_from(&paths)))
}

/// Tests resolve their own scratch setup directly, never a shared one.
#[cfg(test)]
pub(crate) fn current() -> Snapshot<Resolved> {
    Snapshot::Current(environment_paths().and_then(|paths| resolve_from(&paths)))
}

#[cfg(not(test))]
fn environment_paths() -> Result<Caprice32Paths, String> {
    Caprice32Paths::from_environment()
}

/// Tests never read the developer's own setup, program or PATH.
#[cfg(test)]
fn environment_paths() -> Result<Caprice32Paths, String> {
    Ok(TEST_PATHS
        .with(|paths| paths.borrow().clone())
        .unwrap_or(Caprice32Paths {
            setup_file: "/nonexistent-emuwiz-test/caprice32_setup.json".into(),
            seed_directory: "/nonexistent-emuwiz-test/caprice32".into(),
        }))
}

#[cfg(test)]
thread_local! {
    static TEST_PATHS: std::cell::RefCell<Option<Caprice32Paths>> =
        const { std::cell::RefCell::new(None) };
    /// The test stand-in for the catalogue: one entry, a game key and the
    /// whole-file SHA-256 it lists. Unset means an empty catalogue.
    static TEST_CATALOGUE: std::cell::RefCell<Option<(String, [u8; 32])>> =
        const { std::cell::RefCell::new(None) };
}

/// The click-time catalogue answer for `path`: the TOSEC whole-file match
/// must still hold, for Amstrad CPC, with exactly the key Play was offered
/// for. Core then recomputes the digest that entry lists from the bytes it
/// read (and copies), so this answer alone never vouches for the bytes.
fn verified_identity(expected_game_key: &str, path: &Path) -> Result<VerifiedCpcIdentity, String> {
    #[cfg(not(test))]
    {
        let (database, config) = archivefs_core::launch::default_tosec_identity_paths()
            .ok_or("the library catalogue location is unknown")?;
        archivefs_core::launch::caprice32_setup::catalogue_identity_at(
            &database,
            &config,
            path,
            expected_game_key,
        )
    }
    // GUI tests replace only the database read: the stand-in answers like a
    // catalogue entry (key plus listed digest), and Core's own comparison
    // with the bytes accepts or refuses it. The database read itself and the
    // same comparison are covered together in Core
    // (`a_same_size_same_second_swap_is_refused_by_saved_evidence_and_by_the_byte_comparison`).
    #[cfg(test)]
    {
        let _ = (expected_game_key, path);
        match TEST_CATALOGUE.with(|entry| entry.borrow().clone()) {
            Some((key, listed)) => VerifiedCpcIdentity::from_catalogue_match(
                key,
                "sha256".into(),
                listed.iter().map(|b| format!("{b:02x}")).collect(),
            ),
            None => Err("no catalogue match".into()),
        }
    }
}

fn invalidate() {
    #[cfg(not(test))]
    RESOLVER.invalidate();
}

fn previously_offered() -> bool {
    #[cfg(not(test))]
    {
        matches!(RESOLVER.previous(), Some(Ok((_, resolution))) if resolution.standalone_input().is_some())
    }
    #[cfg(test)]
    {
        false
    }
}

/// What background tile checks key their cached verdicts on. Reading it
/// starts no check and touches no file, so it is safe on every frame.
pub(crate) fn plan_signature() -> (u64, Option<archivefs_core::launch::StandaloneProfileInput>) {
    #[cfg(not(test))]
    {
        (
            RESOLVER.generation(),
            match RESOLVER.previous() {
                Some(Ok((_, resolution))) => resolution.standalone_input(),
                Some(Err(_)) => Some(unknown_profile_input()),
                None => None,
            },
        )
    }
    #[cfg(test)]
    {
        (0, None)
    }
}

fn unknown_profile_input() -> archivefs_core::launch::StandaloneProfileInput {
    archivefs_core::launch::StandaloneProfileInput {
        adapter_id: ADAPTER_KEY,
        profile_id: archivefs_core::launch::caprice32_setup::UNSELECTED_PROFILE_ID.into(),
        profile_path: None,
        eligible: false,
        firmware: archivefs_core::launch::FirmwareReadiness::Unknown,
    }
}

/// The planner candidate for Blue's standalone scan: present when a
/// Caprice32 program (or a PATH link to one) exists or a setup was started,
/// eligible only when the whole setup is complete and was checked recently.
pub(crate) fn standalone_profile_input() -> Option<archivefs_core::launch::StandaloneProfileInput> {
    match current() {
        Snapshot::Current(Ok((_, resolution))) => resolution.standalone_input(),
        Snapshot::Current(Err(_)) | Snapshot::Unavailable => Some(unknown_profile_input()),
        Snapshot::Checking => previously_offered().then(unknown_profile_input),
    }
}

#[derive(Clone)]
pub(crate) struct Request {
    path: PathBuf,
    game_key: String,
    profile_id: String,
    /// The program's file identity when Play was offered.
    executable: CapturedFileIdentity,
}

fn is_caprice32(candidate: &LaunchCandidate) -> bool {
    matches!(
        candidate.target,
        LaunchTarget::Standalone {
            adapter_id: ADAPTER_KEY,
            ..
        }
    )
}

/// The setup facts an offer needs, read from the last background check.
struct OfferContext {
    reason: Option<String>,
    executable: Option<CapturedFileIdentity>,
}

impl Request {
    fn offer(
        plan: &LaunchPlan,
        candidate: &LaunchCandidate,
        context: impl FnOnce() -> OfferContext,
    ) -> Result<Self, String> {
        let LaunchTarget::Standalone {
            adapter_id: ADAPTER_KEY,
            profile_id,
            ..
        } = &candidate.target
        else {
            return Err("The selected candidate is not native Caprice32.".into());
        };
        if plan.platform_id.as_deref() != Some(PLATFORM_ID) {
            return Err("A resolved Amstrad CPC identity is required. Recheck this game.".into());
        }
        // RetroArch's launch-only `unverified:` key settles the platform for
        // that route only: it is never an identity native Caprice32 accepts.
        let game_key = plan
            .game_key
            .clone()
            .filter(|key| is_identity_key(key) && TosecDiskPlatform::AmstradCpc.owns_game_key(key))
            .ok_or("Native Caprice32 needs a catalogue-verified Amstrad CPC identity; this game has none. RetroArch's Caprice32 core can still play it.")?;
        let path = candidate
            .content
            .resolved_path
            .as_deref()
            .filter(|path| path.is_absolute())
            .ok_or("No direct Amstrad CPC disk or tape file is available.")?;
        if candidate.content.requires_mount
            || candidate.content.container != Some(LaunchContainerKind::PlainFile)
            || media_format_for(path).is_none()
        {
            return Err("Native Caprice32 launches only a direct .dsk disk or .cdt tape image. IPF, snapshots, cartridges and archives are not launched.".into());
        }
        let context = context();
        if candidate.readiness == LaunchReadiness::Blocked || !candidate.blockers.is_empty() {
            return Err(context.reason.unwrap_or_else(|| {
                candidate
                    .blockers
                    .first()
                    .map(|blocker| blocker.detail.clone())
                    .unwrap_or_else(|| "Caprice32 is not ready. Complete its setup.".into())
            }));
        }
        // The only caveat Play may carry is the firmware one the user accepted.
        if let Some(other) = candidate
            .warnings
            .iter()
            .find(|warning| warning.kind != LaunchWarningKind::FirmwarePresentUnverified)
        {
            return Err(other.detail.clone());
        }
        if let Some(reason) = context.reason {
            return Err(reason);
        }
        let executable = context
            .executable
            .ok_or("Caprice32 is not ready. Complete its setup.")?;
        // The game file itself is not touched here: this runs on every
        // redraw. The launch worker opens, hashes and identifies it.
        Ok(Self {
            path: path.to_owned(),
            game_key,
            profile_id: profile_id.clone(),
            executable,
        })
    }

    pub(crate) fn key(&self) -> (PathBuf, String) {
        (self.path.clone(), ADAPTER_KEY.into())
    }

    pub(crate) fn execute(self) -> Result<Box<LaunchedCaprice32>, String> {
        let paths = Caprice32Paths::from_environment()?;
        self.execute_with(&paths, std::env::var_os("PATH").as_deref(), || {
            SandboxManager::from_environment()
        })
    }

    fn execute_with(
        self,
        paths: &Caprice32Paths,
        path_env: Option<&std::ffi::OsStr>,
        open_manager: impl FnOnce() -> Result<
            (
                SandboxManager,
                archivefs_core::launch::safe_launch_sandbox::CleanupReport,
            ),
            archivefs_core::launch::safe_launch_sandbox::SafeLaunchSandboxError,
        >,
    ) -> Result<Box<LaunchedCaprice32>, String> {
        let metadata = std::fs::symlink_metadata(&self.path).map_err(|error| {
            format!("Caprice32 was not started: the game file cannot be read ({error}).")
        })?;
        if !metadata.is_file() {
            return Err(
                "Caprice32 was not started: the game is not a regular, non-symlinked file.".into(),
            );
        }
        launch_selected_cpc(
            paths,
            path_env,
            &self.profile_id,
            &self.executable,
            &self.path,
            &self.game_key,
            &CapturedFileIdentity::capture(&metadata),
            |path, _, _| verified_identity(&self.game_key, path),
            open_manager,
        )
        .map(Box::new)
        .map_err(|refusal| refusal.to_string())
    }
}

fn environment_context() -> OfferContext {
    match current() {
        Snapshot::Current(Ok((_, resolution))) => OfferContext {
            reason: resolution.first_blocker(),
            executable: resolution.executable_identity,
        },
        Snapshot::Current(Err(error)) => OfferContext {
            reason: Some(error),
            executable: None,
        },
        Snapshot::Checking => OfferContext {
            reason: Some(CHECKING.into()),
            executable: None,
        },
        Snapshot::Unavailable => OfferContext {
            reason: Some(UNAVAILABLE.into()),
            executable: None,
        },
    }
}

/// Whether `reason` only says the background check has not answered yet.
pub(super) fn is_checking(reason: &str) -> bool {
    reason == CHECKING
}

pub(super) fn offer_for(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> Option<Result<Request, String>> {
    is_caprice32(candidate).then(|| Request::offer(plan, candidate, environment_context))
}

fn machine_label(machine: Caprice32Machine) -> &'static str {
    match machine {
        Caprice32Machine::Cpc464 => "CPC 464",
        Caprice32Machine::Cpc664 => "CPC 664",
        Caprice32Machine::Cpc6128 => "CPC 6128",
    }
}

/// Said under the Model row while a model without a disc ROM is chosen, with
/// the model to switch to when its ROM files are already there.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct NoDiscRomNote {
    pub(super) text: String,
    pub(super) offer: Option<Caprice32Machine>,
}

/// A CPC 464 has no disc ROM, so a disk game never starts on it. Say so
/// where the model is chosen and offer a model that can, not a dead end
/// (owner instruction 15, #753). `disc_ready` is
/// `Caprice32Resolution::disc_ready_machines`. EmuWiz adds no ROM.
pub(super) fn no_disc_rom_note(
    machine: Option<Caprice32Machine>,
    disc_ready: &[Caprice32Machine],
) -> Option<NoDiscRomNote> {
    let machine = machine.filter(|machine| !machine.has_disc_rom())?;
    let chosen = machine_label(machine);
    let why = format!(
        "{chosen} cannot run disk games: like the real tape-only machine, it has only {} and no disc ROM, so a disk (.dsk) game stops at \"Press PLAY then any key\". Tape (.cdt) games work.",
        machine.required_roms().join(", ")
    );
    Some(match disc_ready.first() {
        Some(&offer) => NoDiscRomNote {
            text: format!(
                "{why} For disk games, use {}: its ROM files, including the disc ROM, are already in your Caprice32 ROM folder.",
                machine_label(offer)
            ),
            offer: Some(offer),
        },
        None => NoDiscRomNote {
            text: format!(
                "{why} For disk games choose CPC 6128 (needs cpc6128.rom and amsdos.rom) or CPC 664 (needs cpc664.rom and amsdos.rom); those files are not all in your Caprice32 rom folder yet. EmuWiz never supplies ROMs."
            ),
            offer: None,
        },
    })
}

/// What the setup panel is editing: the typed-in path and the last message.
#[derive(Default)]
pub(super) struct Panel {
    executable: String,
    message: Option<String>,
    /// The one setup change being applied in the background, if any.
    saving: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
}

/// One explicit change to the setup, applied and saved at once.
pub(super) enum Edit {
    Executable(Option<PathBuf>),
    Machine(Caprice32Machine),
    AcceptUnverified(bool),
    AcknowledgeDisposable(bool),
}

/// Applies `edit` to the stored setup. Accepting the ROMs records the exact
/// bytes present now; a failed edit leaves the stored setup unchanged.
pub(super) fn apply_edit(
    paths: &Caprice32Paths,
    path_env: Option<&std::ffi::OsStr>,
    edit: Edit,
) -> Result<String, String> {
    let mut setup = load_setup(&paths.setup_file)?;
    let done = match edit {
        Edit::Executable(path) => {
            if let Some(path) = &path
                && (!path.is_absolute()
                    || std::fs::canonicalize(path).ok().as_deref() != Some(path.as_path())
                    || !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()))
            {
                return Err(format!(
                    "{} is not a real program file (missing, or reached through a symbolic link). Nothing was changed.",
                    path.display()
                ));
            }
            setup.executable = path;
            "Caprice32 program selection saved."
        }
        Edit::Machine(machine) => {
            setup.machine = Some(machine);
            "Model saved."
        }
        Edit::AcceptUnverified(true) => {
            let resolution = resolve_setup(&setup, path_env);
            if resolution.current_roms.is_empty() {
                return Err(resolution
                    .first_blocker()
                    .unwrap_or_else(|| "Choose the Caprice32 program and model first.".into())
                    + " Nothing was changed.");
            }
            setup.accepted_roms = resolution.current_roms;
            "ROMs accepted as they are now. A changed ROM must be accepted again."
        }
        Edit::AcceptUnverified(false) => {
            setup.accepted_roms.clear();
            "Choice saved."
        }
        Edit::AcknowledgeDisposable(acknowledged) => {
            setup.disposable_session_acknowledged = acknowledged;
            "Choice saved."
        }
    };
    save_setup(&paths.setup_file, &setup)?;
    invalidate();
    Ok(done.into())
}

/// Emulator Setup's "Choose Caprice32 program…": the same program setting
/// and checks as the Launch page's "Use this program", so a Caprice32 that is
/// not on `PATH` can be chosen before any game offers it.
pub(crate) fn select_program(path: PathBuf) -> Result<String, String> {
    let paths = environment_paths()?;
    apply_edit(&paths, path_env().as_deref(), Edit::Executable(Some(path)))
}

/// The program the last background check resolved, if any. Reads nothing.
pub(crate) fn selected_program() -> Option<PathBuf> {
    match current() {
        Snapshot::Current(Ok((_, resolution))) => resolution.executable,
        _ => None,
    }
}

/// Applies one change on a worker thread: accepting the ROMs reads them,
/// which may sit on a sleeping drive. One change at a time.
fn start_edit(panel: &mut Panel, ui: &egui::Ui, edit: Edit) {
    if panel.saving.is_some() {
        return;
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    panel.saving = Some(receiver);
    panel.message = None;
    #[cfg(test)]
    let paths = environment_paths();
    std::thread::spawn(move || {
        #[cfg(not(test))]
        let paths = environment_paths();
        let path_env = path_env();
        let _ = sender.send(paths.and_then(|paths| apply_edit(&paths, path_env.as_deref(), edit)));
    });
    ui.ctx().request_repaint_after(Duration::from_millis(50));
}

/// The whole setup, editable in place. Every control saves immediately and
/// nothing here starts the emulator.
pub(super) fn show_setup(ui: &mut egui::Ui, state: &mut StandaloneLaunchState, open: bool) {
    let active = state.is_active();
    egui::CollapsingHeader::new("Native Caprice32 setup")
        .id_salt("caprice32-setup")
        .default_open(open)
        .show(ui, |ui| {
            let panel = &mut state.caprice32;
            if let Some(saving) = &panel.saving {
                match saving.try_recv() {
                    Ok(result) => {
                        panel.message = Some(result.unwrap_or_else(|error| error));
                        panel.saving = None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        ui.small("Saving…");
                        ui.ctx().request_repaint_after(Duration::from_millis(100));
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        panel.message =
                            Some("The change was not saved. Nothing was changed; try again.".into());
                        panel.saving = None;
                    }
                }
            }
            let (setup, resolution) = match current() {
                Snapshot::Current(Ok(value)) => value,
                Snapshot::Current(Err(error)) => {
                    ui.colored_label(ui.visuals().warn_fg_color, error);
                    if let Ok(paths) = environment_paths() {
                        ui.small(format!(
                            "The setup file is {}. EmuWiz will not overwrite a file it cannot read; move it aside to start a new setup.",
                            paths.setup_file.display()
                        ));
                    }
                    return;
                }
                Snapshot::Checking => {
                    ui.small(CHECKING);
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                    return;
                }
                Snapshot::Unavailable => {
                    ui.colored_label(ui.visuals().warn_fg_color, UNAVAILABLE);
                    ui.ctx().request_repaint_after(Duration::from_secs(1));
                    let mut edit = None;
                    ui.add_enabled_ui(!active && panel.saving.is_none(), |ui| {
                        if ui.button("Find Caprice32 automatically").clicked() {
                            edit = Some(Edit::Executable(None));
                        }
                    });
                    if let Some(edit) = edit {
                        start_edit(panel, ui, edit);
                    }
                    if let Some(message) = &panel.message {
                        ui.label(message.as_str());
                    }
                    return;
                }
            };
            ui.ctx().request_repaint_after(RESOLUTION_TTL);
            let mut edits = Vec::new();
            let editable = !active && panel.saving.is_none();
            ui.add_enabled_ui(editable, |ui| {
                ui.small(RETROARCH_NOTE);
                ui.label(egui::RichText::new("Caprice32 program").strong());
                match &resolution.executable {
                    Some(path) => {
                        ui.small(format!("Using {}", path.display()));
                    }
                    None => {
                        ui.small("No single Caprice32 program is selected.");
                    }
                }
                for found in &resolution.discovered {
                    if setup.executable.as_ref() != Some(found)
                        && ui
                            .button(format!("Always use {}", found.display()))
                            .clicked()
                    {
                        edits.push(Edit::Executable(Some(found.clone())));
                    }
                }
                for refused in &resolution.symlink_refusals {
                    match &refused.eligible_target {
                        Some(target) => {
                            ui.small(format!(
                                "{} is a symbolic link and is not followed by itself; its real program is {}.",
                                refused.link.display(),
                                target.display()
                            ));
                            if setup.executable.as_ref() != Some(target)
                                && ui
                                    .button(format!("Use {}", target.display()))
                                    .clicked()
                            {
                                edits.push(Edit::Executable(Some(target.clone())));
                            }
                        }
                        None => {
                            ui.small(format!(
                                "{} is a symbolic link and is not used.",
                                refused.link.display()
                            ));
                        }
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut panel.executable)
                            .hint_text("Full path to the Caprice32 (cap32) program")
                            .desired_width(280.0),
                    );
                    let typed = panel.executable.trim().to_owned();
                    if ui
                        .add_enabled(!typed.is_empty(), egui::Button::new("Use this program"))
                        .clicked()
                    {
                        edits.push(Edit::Executable(Some(PathBuf::from(typed))));
                    }
                    if setup.executable.is_some()
                        && ui.button("Find Caprice32 automatically").clicked()
                    {
                        edits.push(Edit::Executable(None));
                    }
                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new("Model").strong());
                    for machine in [
                        Caprice32Machine::Cpc464,
                        Caprice32Machine::Cpc664,
                        Caprice32Machine::Cpc6128,
                    ] {
                        if ui
                            .selectable_label(setup.machine == Some(machine), machine_label(machine))
                            .clicked()
                        {
                            edits.push(Edit::Machine(machine));
                        }
                    }
                });
                if let Some(note) = no_disc_rom_note(setup.machine, &resolution.disc_ready_machines)
                {
                    ui.colored_label(ui.visuals().warn_fg_color, note.text.as_str());
                    if let Some(machine) = note.offer
                        && ui
                            .button(format!("Use {} for disk games", machine_label(machine)))
                            .clicked()
                    {
                        edits.push(Edit::Machine(machine));
                    }
                }
                ui.add_space(4.0);
                ui.label(egui::RichText::new("System ROMs").strong());
                match &resolution.rom_folder {
                    Some(folder) => {
                        ui.small(format!(
                            "Read only from {}. EmuWiz never supplies, downloads or changes firmware.",
                            folder.display()
                        ));
                    }
                    None => {
                        ui.small("Select the program to see its rom folder.");
                    }
                }
                for rom in &resolution.roms {
                    if rom.present {
                        ui.small(format!("{}: present, contents not verified", rom.name));
                    } else {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!("{}: missing ({})", rom.name, rom.path.display()),
                        );
                    }
                }
                let mut accepted = !setup.accepted_roms.is_empty()
                    && setup.accepted_roms == resolution.current_roms;
                if ui
                    .checkbox(
                        &mut accepted,
                        "I accept using these ROMs although EmuWiz cannot verify their contents",
                    )
                    .changed()
                {
                    edits.push(Edit::AcceptUnverified(accepted));
                }
                let mut acknowledged = setup.disposable_session_acknowledged;
                if ui
                    .checkbox(
                        &mut acknowledged,
                        "I understand Caprice32 keeps a disk's changes only if I save the disk from its F1 menu (tape changes are always discarded)",
                    )
                    .changed()
                {
                    edits.push(Edit::AcknowledgeDisposable(acknowledged));
                }
                ui.small(DISPOSABLE_SESSION_WARNING);
            });
            if active {
                ui.small("Setup cannot be changed while a game is running.");
            }
            if let Some(edit) = edits.into_iter().next() {
                start_edit(panel, ui, edit);
            }
            if let Some(message) = &panel.message {
                ui.label(message.as_str());
            }
            match resolution.first_blocker() {
                Some(blocker) => {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("Next: {blocker}"));
                }
                None => {
                    ui.small("Setup complete. Your own Caprice32 settings are never read or changed.");
                }
            }
        });
}

pub(super) fn show_offer(
    ui: &mut egui::Ui,
    state: &mut StandaloneLaunchState,
    offer: Result<Request, String>,
) {
    ui.add_space(6.0);
    match offer {
        Ok(request) => {
            ui.small(LIMITATION);
            ui.small(FIRMWARE_CAVEAT);
            ui.small(START_CAVEAT);
            ui.small(SAVE_CAVEAT);
            if is_disk(&request.path) {
                super::kept_disk::show(ui, state, &request.path, Some(MANUAL_SAVE));
            } else {
                ui.small(DISPOSABLE_SESSION_WARNING);
            }
            show_setup(ui, state, false);
            super::show_standalone_launch_action(
                ui,
                state,
                StandaloneLaunchRequest::Caprice32(request),
            )
        }
        Err(reason) => {
            ui.colored_label(ui.visuals().warn_fg_color, reason);
            show_setup(ui, state, true);
        }
    }
}

fn cleanup_line(outcome: &CleanupOutcome) -> Option<String> {
    match outcome {
        CleanupOutcome::Running => None,
        CleanupOutcome::Removed => Some("The temporary workspace was removed.".into()),
        CleanupOutcome::Retained { path, .. } => Some(format!(
            "Caprice32 did not exit cleanly, so its temporary workspace {} is kept for a few minutes for diagnosis and then removed. It holds only copies.",
            path.display()
        )),
        CleanupOutcome::Refused { path, reason } => Some(format!(
            "The temporary workspace {} could not be removed: {reason}. It holds only copies; your game and ROM files were not changed.",
            path.display()
        )),
    }
}

pub(super) fn show_running(ui: &mut egui::Ui, launched: &LaunchedCaprice32) {
    ui.small(format!(
        "Caprice32 running · PID {} · {}",
        launched.process.process.pid,
        machine_label(launched.machine),
    ));
    ui.small(start_line(launched.autostart.as_ref()));
    ui.label(egui::RichText::new(MANUAL_SAVE).strong());
    ui.small(
        "Tape changes are always discarded. Starting the process does not prove the game ran.",
    );
    show_skipped(ui, launched);
}

/// How the session starts, in words.
pub(super) fn start_line(autostart: Option<&Caprice32Autostart>) -> String {
    match autostart {
        Some(autostart) => format!(
            "Caprice32 types {} after reset, as found in the disk's directory.",
            autostart.command()
        ),
        None => "No start command was found, so Caprice32 waits at the BASIC prompt: type RUN\"name for a disk, or |TAPE then RUN\" for a tape.".into(),
    }
}

fn show_skipped(ui: &mut egui::Ui, launched: &LaunchedCaprice32) {
    for (path, reason) in &launched.startup_cleanup_skipped {
        ui.small(format!(
            "Another temporary workspace is still held and was left alone: {} ({reason}). A session that did not exit cleanly is kept for a few minutes.",
            path.display()
        ));
    }
}

pub(super) fn show_exited(ui: &mut egui::Ui, launched: &mut LaunchedCaprice32) {
    if let Some(report) = launched.process.process.poll() {
        ui.label(super::exit_line("Caprice32", report));
    }
    if let Some(line) = cleanup_line(&launched.process.cleanup_outcome()) {
        ui.small(line);
    }
    show_skipped(ui, launched);
}

/// A failed exit, or a workspace that could not be removed, in words.
pub(super) fn exit_failure(launched: &LaunchedCaprice32) -> Option<String> {
    let outcome = launched.process.cleanup_outcome();
    let refused = matches!(outcome, CleanupOutcome::Refused { .. })
        .then(|| cleanup_line(&outcome))
        .flatten();
    let report = launched.process.process.exit_report()?;
    match &report.status {
        Ok(status) if status.success() => refused,
        _ => {
            let said = [
                super::exit_failure_text("Caprice32", report),
                cleanup_line(&outcome),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
            (!said.is_empty()).then_some(said)
        }
    }
}

#[cfg(test)]
#[path = "caprice32_tests.rs"]
mod tests;
