//! Selected SNES launch through Core's native Snes9x preflight.
use super::*;
use archivefs_core::launch::process_spawn::{CapturedFileIdentity, WatchedProcess};
use archivefs_core::launch::snes9x_saves::{
    BesideItem, BesideKind, BesideNotes, Snes9xSaveRoots, StandaloneFolders, beside_game_items,
    beside_game_notes, export_save, export_saves_to_stoppable, keep_offered_item,
    standalone_save_folders, use_offered_item,
};
use archivefs_core::launch::standalone_save_export::{
    ExportDone, ExportStopped, remember_folder, remembered_folder,
};
use archivefs_core::launch::{Snes9xLaunchRequest, preflight_snes9x_launch, spawn_snes9x};
use archivefs_core::patch_manager::{
    Snes9xProfileDiscoveryRoots, discover_snes9x_profiles, resolve_snes9x_native_launch_binding,
};
mod export_job;
use export_job::Outcome;
use sha2::{Digest, Sha256};
use std::io::Read;

#[derive(Clone)]
pub(crate) struct Request {
    plan: LaunchPlan,
    candidate: LaunchCandidate,
    content_identity: CapturedFileIdentity,
}

impl Request {
    fn offer(plan: &LaunchPlan, candidate: &LaunchCandidate) -> Result<Self, String> {
        if !matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "snes9x",
                ..
            }
        ) {
            return Err("The selected candidate is not native Snes9x.".into());
        }
        if candidate.readiness != LaunchReadiness::Ready
            || !candidate.blockers.is_empty()
            || !candidate.warnings.is_empty()
            || candidate.content.requires_mount
            || candidate.content.container != Some(LaunchContainerKind::PlainFile)
        {
            return Err("Only a ready, direct SNES cartridge can launch in Snes9x. Resolve the listed blockers first.".into());
        }
        if plan.platform_id.as_deref() != Some("SNES") || plan.game_key.is_none() {
            return Err("A verified SNES identity is required. Recheck this game.".into());
        }
        let path = candidate
            .content
            .resolved_path
            .as_deref()
            .ok_or("No direct SNES cartridge path is available.")?;
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("sfc") || e.eq_ignore_ascii_case("smc"))
        {
            return Err(
                "Snes9x accepts only a direct .sfc or .smc file; archives are unsupported.".into(),
            );
        }
        Ok(Self {
            plan: plan.clone(),
            candidate: candidate.clone(),
            content_identity: super::row_link::offered(path, capture)?,
        })
    }

    /// The selected Snes9x program (from its profile id).
    fn executable(&self) -> Option<PathBuf> {
        let LaunchTarget::Standalone { profile_id, .. } = &self.candidate.target else {
            return None;
        };
        profile_id.strip_prefix("snes9x:").map(PathBuf::from)
    }

    /// Whether EmuWiz keeps this game's saves for the selected Snes9x (not
    /// the unix port, which uses its own `~/.snes9x`).
    fn keeps_private_saves(&self) -> bool {
        self.executable().is_some_and(|executable| {
            archivefs_core::launch::snes9x_saves::keeps_private_saves(&executable)
        })
    }

    /// The cartridge and its verified key, for the save choice at Play.
    /// `None` for a Snes9x whose saves EmuWiz does not keep.
    pub(crate) fn kept_save(&self) -> Option<(PathBuf, String)> {
        if !self.keeps_private_saves() {
            return None;
        }
        Some((
            self.candidate.content.resolved_path.clone()?,
            self.plan.game_key.clone()?,
        ))
    }

    pub(crate) fn key(&self) -> (PathBuf, String) {
        (
            self.candidate
                .content
                .resolved_path
                .clone()
                .unwrap_or_default(),
            "snes9x".into(),
        )
    }

    pub(crate) fn execute(self) -> Result<WatchedProcess, String> {
        self.execute_with_roots(Snes9xProfileDiscoveryRoots::from_environment())
    }

    fn execute_with_roots(
        self,
        roots: Snes9xProfileDiscoveryRoots,
    ) -> Result<WatchedProcess, String> {
        let LaunchTarget::Standalone { profile_id, .. } = &self.candidate.target else {
            return Err("Snes9x profile binding is no longer available.".into());
        };
        let path = self
            .candidate
            .content
            .resolved_path
            .as_ref()
            .ok_or("SNES cartridge path is unavailable.")?;
        let profile = discover_snes9x_profiles(&roots)
            .profiles
            .into_iter()
            .find(|profile| &profile.profile_id == profile_id)
            .ok_or_else(|| {
                archivefs_core::launch::stop_cause::refused(
                    archivefs_core::launch::stop_cause::StopCause::EmulatorMissing,
                    "The selected Snes9x profile was not rediscovered. Recheck emulator setup.",
                )
            })?;
        let binding =
            resolve_snes9x_native_launch_binding(&profile).map_err(|error| error.detail)?;
        let request = Snes9xLaunchRequest {
            selected_content_path: path.clone(),
            expected_platform_id: "SNES".into(),
            expected_game_key: self.plan.game_key.ok_or_else(|| {
                archivefs_core::launch::stop_cause::refused(
                    archivefs_core::launch::stop_cause::StopCause::IdentityUnknown,
                    "Game identity is unresolved.",
                )
            })?,
            profile_id: profile_id.clone(),
            expected_executable: binding.executable.clone(),
            content_identity: self.content_identity,
            executable_identity: capture(&binding.executable)?,
        };
        let identity = fresh_identity(path, &request.expected_game_key, &request.content_identity)?;
        // A save beside the game that moved on since EmuWiz copied it is the
        // person's choice, never decided here.
        if archivefs_core::launch::snes9x_saves::keeps_private_saves(&binding.executable)
            && let Ok(saves) = Snes9xSaveRoots::from_environment()
            && !beside_game_items(path, &request.expected_game_key, &saves).is_empty()
        {
            return Err(OUTSIDE_SAVE_CHOICE.into());
        }
        let command = preflight_snes9x_launch(&request, &roots, &identity).map_err(|error| {
            let text = format!(
                "Snes9x was not started: {}. Recheck this game and emulator profile.",
                error.detail
            );
            archivefs_core::launch::stop_cause::said(&error, text)
        })?;
        spawn_snes9x(&command, &request.expected_game_key)
            .map_err(|error| format!("Snes9x could not start: {error}"))
    }
}

/// The game file's identity: through the shared link gate when the row
/// involves a library link, otherwise a regular file that is not a link.
fn content_capture(path: &Path) -> Result<CapturedFileIdentity, String> {
    match archivefs_core::launch::linked_content::linked_file_identity(path) {
        Some(linked) => linked,
        None => capture(path),
    }
}

fn capture(path: &Path) -> Result<CapturedFileIdentity, String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("Snes9x content or executable is not a regular non-symlink file.".into());
    }
    Ok(CapturedFileIdentity::capture(&metadata))
}

fn fresh_identity(
    path: &Path,
    expected_key: &str,
    authorized_file: &CapturedFileIdentity,
) -> Result<CanonicalIdentityStatus, String> {
    // A path-based evidence read may block if this ROM is replaced by a FIFO.
    // Read and hash one validated, nonblocking regular-file handle instead.
    let (file, opened) =
        archivefs_core::launch::linked_content::open_content_file(path).map_err(|error| {
            archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::GameFileMissing,
                format!("SNES cartridge could not be opened safely: {error}"),
            )
        })?;
    if opened != *authorized_file || content_capture(path)? != opened {
        return Err(archivefs_core::launch::stop_cause::refused(
            archivefs_core::launch::stop_cause::StopCause::GameFileChanged,
            "SNES cartridge changed since launch was selected.",
        ));
    }
    let mut bytes = Vec::new();
    file.take(archivefs_core::game_identity::MAX_LOOSE_ROM_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::GameNotRead,
                format!("SNES cartridge could not be read: {error}"),
            )
        })?;
    if bytes.len() as u64 > archivefs_core::game_identity::MAX_LOOSE_ROM_BYTES {
        return Err("SNES cartridge exceeds the supported identity size.".into());
    }
    if content_capture(path)? != opened {
        return Err(archivefs_core::launch::stop_cause::refused(
            archivefs_core::launch::stop_cause::StopCause::GameFileChanged,
            "SNES cartridge changed during identity inspection.",
        ));
    }
    let actual_key = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if actual_key != expected_key {
        return Err(archivefs_core::launch::stop_cause::refused(
            archivefs_core::launch::stop_cause::StopCause::IdentityChanged,
            "Fresh SNES cartridge identity no longer matches the selected game.",
        ));
    }
    Ok(CanonicalIdentityStatus::Resolved(
        archivefs_core::launch::ResolvedIdentity {
            platform_id: "SNES".into(),
            game_key: actual_key,
        },
    ))
}

/// Shown wherever Snes9x Play is offered: the launch identity is the SHA-256 of
/// the cartridge file, which is not a DAT check.
pub(crate) const LIMITATION: &str = "Local launch identity (this cartridge file's own SHA-256), not a DAT check. Snes9x is only started; EmuWiz cannot confirm the game runs. Its saves are kept in EmuWiz, not beside the game; settings you change while playing are kept.";

/// Play refuses with this while the person has not chosen between two saves.
pub(crate) const OUTSIDE_SAVE_CHOICE: &str = "Saves beside this game file are waiting for a choice (a changed save, or save states not yet imported). Choose on this game's Launch page or with Play in Blue, then press Play. Nothing was started or changed.";

/// The save comparison for one game, worked out off the drawing thread. The
/// last answer stays shown while it is checked again.
/// What the Launch page shows about this game's saves.
#[derive(Clone, Default)]
struct SaveFacts {
    /// Saves beside the game waiting for a choice.
    items: Vec<BesideItem>,
    notes: BesideNotes,
}

struct SaveCheck {
    last: SaveFacts,
    /// When `last` was worked out; `None` before the first answer.
    at: Option<std::time::Instant>,
    running: Option<std::sync::mpsc::Receiver<SaveFacts>>,
}

type SaveChecks = std::sync::Mutex<std::collections::HashMap<PathBuf, SaveCheck>>;

fn save_checks() -> &'static SaveChecks {
    static CHECKS: std::sync::OnceLock<SaveChecks> = std::sync::OnceLock::new();
    CHECKS.get_or_init(Default::default)
}

/// This game's save facts, checked again every few seconds.
fn save_facts_now(ctx: &egui::Context, rom: &Path, game_key: &str) -> SaveFacts {
    let mut checks = save_checks().lock().unwrap_or_else(|e| e.into_inner());
    let check = checks
        .entry(rom.to_path_buf())
        .or_insert_with(|| SaveCheck {
            last: SaveFacts::default(),
            at: None,
            running: None,
        });
    if let Some(receiver) = &check.running {
        match receiver.try_recv() {
            Ok(change) => {
                check.last = change;
                check.at = Some(std::time::Instant::now());
                check.running = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                check.running = None;
                check.at = Some(std::time::Instant::now());
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
    let due = check.running.is_none()
        && check
            .at
            .is_none_or(|at| at.elapsed() > std::time::Duration::from_secs(3));
    // Looks in the game's own folder: counted against that storage's reader
    // budget, and not started while it is not answering.
    if due && let Some(permit) = crate::storage_gate::permit(rom) {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (rom_path, key, ctx) = (rom.to_path_buf(), game_key.to_string(), ctx.clone());
        std::thread::spawn(move || {
            let _permit = permit;
            let facts = Snes9xSaveRoots::from_environment()
                .map(|roots| SaveFacts {
                    items: beside_game_items(&rom_path, &key, &roots),
                    notes: beside_game_notes(&rom_path),
                })
                .unwrap_or_default();
            let _ = sender.send(facts);
            ctx.request_repaint_after(std::time::Duration::from_secs(3));
        });
        check.running = Some(receiver);
    }
    check.last.clone()
}

fn forget_check(rom: &Path) {
    save_checks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(rom);
}

/// A date as people read it, in local time: "14 November 2023, 22:13". The
/// zone's offset is that of the moment itself, so a July save reads right in
/// December. If this computer's time zone cannot be read, UTC is used and says so.
fn when(seconds: Option<i64>) -> String {
    match seconds {
        Some(seconds) => readable_date(seconds, &|at| time::UtcOffset::local_offset_at(at).ok()),
        None => "an unknown date".into(),
    }
}

pub(crate) fn readable_date(
    seconds: i64,
    offset_at: &dyn Fn(time::OffsetDateTime) -> Option<time::UtcOffset>,
) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let Ok(utc) = time::OffsetDateTime::from_unix_timestamp(seconds) else {
        return "an unknown date".into();
    };
    let offset = offset_at(utc);
    let at = utc.to_offset(offset.unwrap_or(time::UtcOffset::UTC));
    format!(
        "{} {} {}, {:02}:{:02}{}",
        at.day(),
        MONTHS[usize::from(u8::from(at.month())) - 1],
        at.year(),
        at.hour(),
        at.minute(),
        if offset.is_some() { "" } else { " (UTC)" }
    )
}

/// The saves part of the Snes9x offer: the choice when the save beside the
/// game moved on, and Export.
fn show_saves(ui: &mut egui::Ui, request: &Request) {
    let (Some(rom), Some(key)) = (
        request.candidate.content.resolved_path.as_deref(),
        request.plan.game_key.as_deref(),
    ) else {
        return;
    };
    let note = |ui: &mut egui::Ui, result: Result<String, String>| {
        ui.ctx()
            .data_mut(|data| data.insert_temp(export_job::note_id(rom), result));
    };
    let facts = save_facts_now(ui.ctx(), rom, key);
    if !facts.items.is_empty() && request.keeps_private_saves() {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "Your own Snes9x saves for this game are waiting for a choice. EmuWiz will not choose for you.",
        );
        if export_job::running(ui.ctx(), rom)
            .is_some_and(|job| job.kind == export_job::Kind::Choice)
        {
            // The answer is being carried out (a snapshot is made first); no
            // second one can be given, and Play stays refused until it is done.
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Saving your choice… the earlier save is kept first. Play waits until this is done.");
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(250));
        } else if let (Some(answer), _) = show_beside_items(ui, &facts.items)
            && start_answer(ui.ctx(), rom, key, answer).is_none()
        {
            note(ui, Err(CHOICE_NOT_STARTED.into()));
        }
    }
    if let Some(linked) = request.executable().and_then(|executable| {
        Snes9xSaveRoots::from_environment().ok().and_then(|roots| {
            archivefs_core::launch::snes9x_saves::linked_settings_file(&executable, &roots)
        })
    }) {
        ui.small(linked_settings_message(&linked));
    }
    if let Some(cheats) = &facts.notes.cheats {
        ui.small(format!(
            "Snes9x's own cheat file {} is not used when EmuWiz starts Snes9x. Nothing was copied or switched on.",
            cheats.display()
        ));
    }
    if let Some(undo) = &facts.notes.undo {
        ui.small(format!(
            "{} is Snes9x's copy of a state from before it was loaded; it stays beside the game.",
            undo.display()
        ));
    }
    show_export(ui, request, rom, key, &note);
    let shown: Option<Result<String, String>> = ui
        .ctx()
        .data(|data| data.get_temp(export_job::note_id(rom)));
    match shown {
        Some(Ok(text)) => {
            ui.small(text);
        }
        Some(Err(text)) => {
            ui.colored_label(ui.visuals().warn_fg_color, text);
        }
        None => {}
    }
}

/// A person's answer about one save beside the game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BesideAnswer {
    /// Copy in the person's file at this path (replacing EmuWiz's, which is
    /// kept first).
    Use(BesideItem),
    /// Keep EmuWiz's, or leave it out: not asked again until it changes.
    Keep(BesideItem),
}

/// The two lines about the dates of the saves, and which is the newer when
/// that is certain. The date of a save is the date of the progress: a copy
/// EmuWiz made shows the date of the save it came from, never the moment of
/// copying; when that is not known there is no "newest" at all.
pub(crate) fn save_lines(item: &BesideItem) -> (String, String) {
    let outside_newer = match (item.outside_modified_unix, item.inside_progress_unix) {
        (Some(outside), Some(inside)) if outside != inside => Some(outside > inside),
        _ => None,
    };
    let newest = |newer: bool| if newer { "  (newest)" } else { "" };
    let yours = format!(
        "Yours, in {}: saved {}{}",
        item.outside
            .parent()
            .map_or_else(String::new, |folder| folder.display().to_string()),
        when(item.outside_modified_unix),
        newest(outside_newer == Some(true))
    );
    let theirs = match (item.inside_is_copy, item.inside_progress_unix) {
        (true, Some(from)) => format!(
            "EmuWiz's: a copy of your save from {}{}",
            when(Some(from)),
            newest(outside_newer == Some(false))
        ),
        (true, None) => "EmuWiz's: a copy of one of your saves (its date was not recorded)".into(),
        (false, Some(own)) => format!(
            "EmuWiz's: saved {}{}",
            when(Some(own)),
            newest(outside_newer == Some(false))
        ),
        (false, None) => "EmuWiz's: a save whose date is not certain".into(),
    };
    (yours, theirs)
}

fn kind_label(item: &BesideItem) -> String {
    match item.kind {
        BesideKind::BatterySave => "Battery save (the game's own save)".into(),
        BesideKind::State(slot) => format!("Save state, slot {slot}"),
    }
}

/// One row per save beside the game, the same on the Launch page and in
/// Blue's Play dialog. Returns the answer clicked this frame and the first
/// button, for controller focus.
pub(crate) fn show_beside_items(
    ui: &mut egui::Ui,
    items: &[BesideItem],
) -> (Option<BesideAnswer>, Option<egui::Response>) {
    let mut answer = None;
    let mut first = None;
    for item in items {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(kind_label(item)).strong());
        let (yours, theirs) = save_lines(item);
        ui.small(yours);
        if item.replaces {
            ui.small(theirs);
        } else {
            ui.small("EmuWiz has no save here yet.");
        }
        let (use_text, keep_text) = if let Some(why) = &item.incompatible {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("Incompatible: {why}. It cannot be imported."),
            );
            (None, "OK, leave it out")
        } else if item.replaces {
            (Some("Use yours"), "Keep EmuWiz's")
        } else {
            (Some("Import a copy"), "Leave it out")
        };
        if matches!(item.kind, BesideKind::State(_)) && item.incompatible.is_none() {
            ui.small("Made outside EmuWiz, so whether this Snes9x loads it is unknown. Your file is never changed.");
        }
        ui.horizontal_wrapped(|ui| {
            if let Some(text) = use_text {
                let button = ui.button(text);
                if button.clicked() {
                    answer = Some(BesideAnswer::Use(item.clone()));
                }
                first.get_or_insert(button);
            }
            let button = ui.button(keep_text);
            if button.clicked() {
                answer = Some(BesideAnswer::Keep(item.clone()));
            }
            first.get_or_insert(button);
        });
    }
    (answer, first)
}

/// Carries out an answer with the core functions; the text to show.
/// Carries out a save choice on a worker (a snapshot is made first, which can
/// wait on storage), then re-reads what is waiting. Returns the job's number
/// for [`take_answer`], or `None` if nothing was started (an export or
/// another choice is running for this game: say so, offer nothing twice).
pub(crate) fn start_answer(
    ctx: &egui::Context,
    rom: &Path,
    key: &str,
    answer: BesideAnswer,
) -> Option<u64> {
    let (rom, key) = (rom.to_path_buf(), key.to_string());
    let context = ctx.clone();
    export_job::start(ctx, &rom.clone(), export_job::Kind::Choice, move |_| {
        // An older list (from an earlier job or the Launch page) is never picked up.
        context.data_mut(|data| data.remove::<Vec<BesideItem>>(fresh_id(&rom)));
        let result = answer_beside(&rom, &key, &answer);
        forget_check(&rom);
        // Whatever the outcome (done, refused or failed), what is waiting now
        // is read again here, on the worker: the next row's fingerprints are
        // the new ones, and nothing left means Play can go on.
        let fresh = Snes9xSaveRoots::from_environment()
            .map(|roots| beside_game_items(&rom, &key, &roots))
            .ok();
        context.data_mut(|data| match fresh {
            Some(items) => {
                data.insert_temp(fresh_id(&rom), items);
            }
            None => {
                data.remove::<Vec<BesideItem>>(fresh_id(&rom));
            }
        });
        Outcome::Said(result)
    })
}

fn fresh_id(rom: &Path) -> egui::Id {
    egui::Id::new(("snes9x-choice-fresh", rom))
}

/// The saves waiting for a choice as the worker last read them (after an
/// answer), handed over once; `None` if it could not read them.
pub(crate) fn take_fresh_items(ctx: &egui::Context, rom: &Path) -> Option<Vec<BesideItem>> {
    ctx.data_mut(|data| {
        let items = data.get_temp::<Vec<BesideItem>>(fresh_id(rom));
        data.remove::<Vec<BesideItem>>(fresh_id(rom));
        items
    })
}

/// Where a save choice given with [`start_answer`] stands.
pub(crate) enum Answered {
    /// Still being carried out: nothing may start yet.
    Working,
    /// Carried out; the line (or failure) to show. Handed over once.
    Done(Result<String, String>),
    /// Not running and no line for it: never wait for it; treat as a failure.
    Lost,
}

pub(crate) fn take_answer(ctx: &egui::Context, rom: &Path, job: u64) -> Answered {
    match export_job::standing(ctx, rom, job) {
        export_job::Standing::Working => Answered::Working,
        export_job::Standing::Done(line) => Answered::Done(line),
        export_job::Standing::Lost => Answered::Lost,
    }
}

/// The line shown when a choice could not even be started.
pub(crate) const CHOICE_NOT_STARTED: &str = "Another save action for this game is still running. Wait for it to finish, then answer again. Nothing was changed.";

pub(crate) fn answer_beside(
    rom: &Path,
    key: &str,
    answer: &BesideAnswer,
) -> Result<String, String> {
    let roots = Snes9xSaveRoots::from_environment()?;
    match answer {
        BesideAnswer::Use(item) => {
            let name = file_name(&item.outside);
            use_offered_item(rom, key, &roots, item)
                .map(|kept| used_message(&name, kept.as_deref()))
        }
        BesideAnswer::Keep(item) => {
            let name = file_name(&item.outside);
            keep_offered_item(rom, key, &roots, item).map(|()| {
                format!("{name}: nothing copied. You are asked again only if it changes.")
            })
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn linked_settings_message(linked: &Path) -> String {
    format!(
        "{} is a link, so EmuWiz will not change it. Settings changed while playing are kept in \
         EmuWiz's snes9x-settings-backups folder instead.",
        linked.display()
    )
}

/// What "use yours" did. EmuWiz's replaced battery save or state is a
/// snapshot the Saves page restores (with Undo); a state stays compatibility
/// Unknown.
fn used_message(name: &str, kept: Option<&Path>) -> String {
    let battery = Path::new(name).extension().is_some_and(|e| e == "srm");
    match kept {
        Some(_) if battery => format!(
            "{name} copied in. EmuWiz's earlier one was kept as a snapshot: restore it (with Undo) from this game's Saves page."
        ),
        Some(_) => format!(
            "{name} copied in. EmuWiz's earlier state in that slot was kept as a snapshot: restore it (with Undo) from this game's Saves page. Whether your Snes9x loads a restored state is not proven."
        ),
        None => format!("{name} copied in. Your file was not changed."),
    }
}

/// An export waiting for the person: where, and what was already allowed.
#[derive(Clone)]
struct PendingExport {
    folders: StandaloneFolders,
    stopped: ExportStopped,
    allow_game_folder: bool,
}

/// The export itself, for a worker thread: the same protected export as
/// ever, stopping between files when `cancelled` says so.
fn export_outcome(
    rom: &Path,
    key: &str,
    folders: StandaloneFolders,
    allow: bool,
    replace: bool,
    cancelled: &dyn Fn() -> bool,
) -> Outcome {
    let result = Snes9xSaveRoots::from_environment()
        .map_err(ExportStopped::Refused)
        .and_then(|roots| {
            export_saves_to_stoppable(rom, key, &roots, &folders, allow, replace, cancelled)
        });
    match result {
        Ok(done) => Outcome::Said(Ok(written(&done))),
        Err(stopped @ (ExportStopped::Exists(_) | ExportStopped::GameFolder(_))) => {
            Outcome::Ask(PendingExport {
                folders,
                stopped,
                allow_game_folder: allow,
            })
        }
        Err(ExportStopped::Refused(why)) => Outcome::Said(Err(why)),
    }
}

fn same_folder(folder: &Path) -> StandaloneFolders {
    StandaloneFolders {
        battery: folder.to_path_buf(),
        states: folder.to_path_buf(),
    }
}

fn written(done: &[ExportDone]) -> String {
    let mut lines = Vec::new();
    for done in done {
        match done {
            ExportDone::Written(path) => lines.push(format!("Exported {}", path.display())),
            ExportDone::Replaced { path, backup } => lines.push(format!(
                "Replaced {} (the earlier file was kept in {})",
                path.display(),
                backup.display()
            )),
        }
    }
    lines.join("\n")
}

/// Export: to the remembered folder (a new folder in EmuWiz's save-exports
/// until one is chosen), a folder chosen now, or where Snes9x on its own
/// reads saves and states. Whatever is in the way is asked about first;
/// nothing is overwritten silently and the game's folder needs permission.
fn show_export(
    ui: &mut egui::Ui,
    request: &Request,
    rom: &Path,
    key: &str,
    note: &dyn Fn(&mut egui::Ui, Result<String, String>),
) {
    let pending_id = export_job::pending_id(rom);
    let config_dir = archivefs_core::app_dirs::config_dir().ok();
    let remembered = config_dir
        .as_deref()
        .and_then(|dir| remembered_folder(dir, "Snes9x"));
    let executable = match &request.candidate.target {
        LaunchTarget::Standalone { profile_id, .. } => {
            profile_id.strip_prefix("snes9x:").map(PathBuf::from)
        }
        _ => None,
    };
    // The work runs on its own thread (export_job); its answer, or the
    // question it stopped at, is waiting in the app's memory when it is done.
    let run = |ui: &mut egui::Ui, folders: StandaloneFolders, allow: bool, replace: bool| {
        let (rom, key) = (rom.to_path_buf(), key.to_string());
        export_job::start(
            ui.ctx(),
            &rom.clone(),
            export_job::Kind::Export,
            move |cancelled| export_outcome(&rom, &key, folders, allow, replace, cancelled),
        );
    };
    let choose_and_run = |ui: &mut egui::Ui, clicked: bool| {
        // Told apart by game, so a late answer never exports another one.
        let chosen = crate::ui::picker::Dialog::new()
            .of(rom)
            .set_title("Export the Snes9x saves to")
            .pick_folder_if(ui.ctx(), clicked);
        if let Some(folder) = chosen {
            if let Some(dir) = config_dir.as_deref()
                && let Err(why) = remember_folder(dir, "Snes9x", &folder)
            {
                note(ui, Err(why));
            }
            run(ui, same_folder(&folder), false, false);
        }
    };
    let cancel = |ui: &mut egui::Ui| {
        ui.ctx()
            .data_mut(|data| data.remove::<PendingExport>(pending_id));
    };

    if let Some(job) = export_job::running(ui.ctx(), rom) {
        // A save choice shows its own words above; nothing to cancel there.
        if job.kind == export_job::Kind::Choice {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(if job.stopping() {
                "Stopping the export after the file it is on…"
            } else {
                "Exporting the saves… the window stays usable; you can leave this page."
            });
            if !job.stopping() && ui.button("Cancel").clicked() {
                job.ask_to_stop();
            }
        });
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
        return;
    }
    let pending: Option<PendingExport> = ui.ctx().data(|data| data.get_temp(pending_id));
    if let Some(pending) = pending {
        let (question, go) = match &pending.stopped {
            ExportStopped::Exists(path) => (
                format!(
                    "{} is already there. Replace it (EmuWiz keeps a backup of it first), export somewhere else, or cancel?",
                    path.display()
                ),
                "Replace (keeps a backup)",
            ),
            ExportStopped::GameFolder(path) => (
                format!(
                    "{} is the game's own folder. EmuWiz writes there only if you allow it, for this export only.",
                    path.display()
                ),
                "Allow and export beside the game",
            ),
            ExportStopped::Refused(_) => {
                cancel(ui);
                return;
            }
        };
        ui.colored_label(ui.visuals().warn_fg_color, question);
        ui.horizontal_wrapped(|ui| {
            if ui.button(go).clicked() {
                match pending.stopped {
                    ExportStopped::Exists(_) => {
                        run(ui, pending.folders.clone(), pending.allow_game_folder, true)
                    }
                    _ => run(ui, pending.folders.clone(), true, false),
                }
            }
            let clicked = ui.button("Export elsewhere…").clicked();
            choose_and_run(ui, clicked);
            if ui.button("Cancel").clicked() {
                cancel(ui);
            }
        });
        return;
    }

    ui.horizontal_wrapped(|ui| {
        let export_hover = match &remembered {
            Some(folder) => format!(
                "Copies EmuWiz's battery save and save states for this game to {}, named as Snes9x expects. Nothing is overwritten without asking.",
                folder.display()
            ),
            None => "Copies EmuWiz's battery save and save states for this game into a new folder in EmuWiz's save-exports folder, named as Snes9x expects. Nothing is overwritten.".into(),
        };
        if ui.button("Export save").on_hover_text(export_hover).clicked() {
            match &remembered {
                Some(folder) => run(ui, same_folder(folder), false, false),
                None => {
                    let (rom, key) = (rom.to_path_buf(), key.to_string());
                    export_job::start(ui.ctx(), &rom.clone(), export_job::Kind::Export, move |_| {
                        let result = Snes9xSaveRoots::from_environment().and_then(|roots| {
                            let folder =
                                archivefs_core::save_library::preserve::default_export_root()
                                    .map_err(|error| error.to_string())?;
                            export_save(&rom, &key, &roots, &folder)
                        });
                        Outcome::Said(result.map(|path| {
                            format!("Exported to {}, named as Snes9x expects.", path.display())
                        }))
                    });
                }
            }
        }
        let clicked = ui
            .button("Export to a folder…")
            .on_hover_text("Choose a folder; EmuWiz remembers it for the next export.")
            .clicked();
        choose_and_run(ui, clicked);
        if let Some(executable) = &executable
            && ui
                .button("Export to Snes9x's own save folder")
                .on_hover_text("Where Snes9x started on its own looks for this game's save and states, from its own settings. That is often the game's own folder, which EmuWiz asks about first.")
                .clicked()
        {
            // Working out where Snes9x looks reads its settings file: also off
            // the interface thread.
            let (rom, key, executable) = (rom.to_path_buf(), key.to_string(), executable.clone());
            export_job::start(ui.ctx(), &rom.clone(), export_job::Kind::Export, move |cancelled| {
                match Snes9xSaveRoots::from_environment()
                    .ok()
                    .and_then(|roots| standalone_save_folders(&executable, &rom, &roots))
                {
                    Some(folders) => export_outcome(&rom, &key, folders, false, false, cancelled),
                    None => Outcome::Said(Err(
                        "Snes9x's own save folder could not be worked out.".into(),
                    )),
                }
            });
        }
        let open = remembered.clone().or_else(|| {
            archivefs_core::save_library::preserve::default_export_root().ok()
        });
        if let Some(folder) = open
            && ui
                .button("Open export folder")
                .on_hover_text(folder.display().to_string())
                .clicked()
        {
            std::thread::spawn(move || {
                use archivefs_core::identity_source::romm::manual::ManualOpener;
                let _ = std::fs::create_dir_all(&folder);
                let _ = archivefs_core::identity_source::romm::manual::DesktopManualOpener
                    .open(&folder);
            });
        }
    });
}

pub(super) fn offer_for(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> Option<Result<Request, String>> {
    matches!(
        candidate.target,
        LaunchTarget::Standalone {
            adapter_id: "snes9x",
            ..
        }
    )
    .then(|| Request::offer(plan, candidate))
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
            show_saves(ui, &request);
            super::show_standalone_launch_action(
                ui,
                state,
                StandaloneLaunchRequest::Snes9x(request),
            )
        }
        Err(reason) => {
            ui.colored_label(ui.visuals().warn_fg_color, reason);
        }
    }
}

pub(super) fn show_running(ui: &mut egui::Ui, process: &WatchedProcess) {
    ui.small(format!("Snes9x running · PID {}", process.pid));
    ui.small("Starting the process does not prove the game ran.");
}

pub(super) fn show_exited(ui: &mut egui::Ui, process: &mut WatchedProcess) {
    if let Some(report) = process.poll() {
        ui.label(super::exit_line("Snes9x", report));
    }
}

pub(super) fn exit_failure(
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> Option<String> {
    match &report.status {
        Ok(status) if status.success() => None,
        _ => super::exit_failure_text("Snes9x", report),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use archivefs_core::launch::{CandidatePreference, FirmwareReadiness, LaunchContentRef};
    use std::collections::BTreeMap;

    fn fixture(
        code: i32,
    ) -> (
        tempfile::TempDir,
        Snes9xProfileDiscoveryRoots,
        LaunchPlan,
        LaunchCandidate,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("homebrew.sfc");
        let homebrew = vec![0x5a_u8; 4096];
        std::fs::write(&game, homebrew).unwrap();
        let executable = dir.path().join("snes9x");
        write_script_without_holding_it(&executable, &format!("#!/bin/sh\nexit {code}\n"));
        let roots = Snes9xProfileDiscoveryRoots {
            explicit_executables: vec![executable.clone()],
            path_override: None,
            known_version_outputs: BTreeMap::new(),
        };
        let report =
            crate::selected_evidence_page::gather_selected_evidence_fast(&game, Some("SNES"))
                .unwrap();
        let CanonicalIdentityStatus::Resolved(identity) =
            archivefs_core::launch::canonical_identity_from_game_report(
                &report.game_identity_report,
            )
            .0
        else {
            panic!("disposable SNES fixture has unresolved identity")
        };
        let profile = discover_snes9x_profiles(&roots)
            .profiles
            .into_iter()
            .next()
            .unwrap();
        let candidate = LaunchCandidate {
            target: LaunchTarget::Standalone {
                adapter_id: "snes9x",
                profile_id: profile.profile_id,
                profile_path: None,
            },
            content: LaunchContentRef {
                kind: None,
                container: Some(LaunchContainerKind::PlainFile),
                resolved_path: Some(game),
                requires_mount: false,
                provenance: "test".into(),
            },
            firmware: FirmwareReadiness::NotRequired,
            blockers: vec![],
            warnings: vec![],
            readiness: LaunchReadiness::Ready,
            preference: CandidatePreference::SoleEligible,
        };
        let plan = LaunchPlan {
            platform_id: Some(identity.platform_id),
            game_key: Some(identity.game_key),
            candidates: vec![candidate.clone()],
            summary: Default::default(),
            media_topology: None,
        };
        (dir, roots, plan, candidate)
    }

    #[test]
    fn play_knows_which_save_to_check_before_starting_snes9x() {
        // Reads the row's link answer as a background worker does.
        let _worker = crate::storage_gate::as_worker();
        let (_dir, _roots, plan, candidate) = fixture(0);
        // The fixture's program is the unix port (`snes9x`): it keeps its own
        // saves in ~/.snes9x, so Play asks nothing about files beside the game.
        let typed = |candidate: &LaunchCandidate| {
            super::super::TypedLaunchRequest::Standalone(
                super::super::StandaloneLaunchRequest::Snes9x(
                    Request::offer(&plan, candidate).unwrap(),
                ),
            )
        };
        assert_eq!(typed(&candidate).kept_save(), None);
        // snes9x-gtk keeps them in EmuWiz's folder, so Play checks first.
        let mut gtk = candidate.clone();
        gtk.target = LaunchTarget::Standalone {
            adapter_id: "snes9x",
            profile_id: "snes9x:/opt/snes9x/snes9x-gtk".into(),
            profile_path: None,
        };
        assert_eq!(
            typed(&gtk).kept_save(),
            Some((
                candidate.content.resolved_path.clone().unwrap(),
                plan.game_key.clone().unwrap()
            ))
        );
    }

    /// A replaced battery save or state is restorable (with Undo) from the
    /// Saves page; a state also says its compatibility is not proven.
    #[test]
    fn a_replaced_snes9x_save_or_state_points_to_its_undo() {
        let copy = Path::new("/data/snapshots/save-choice-1-0");
        assert!(used_message("Game.srm", Some(copy)).contains("(with Undo)"));
        let state = used_message("Game.003", Some(copy));
        assert!(
            state.contains("(with Undo)") && state.contains("not proven"),
            "{state}"
        );
        assert!(!used_message("Game.003", None).contains("Undo"));
    }

    /// Writes an executable script through a short-lived `sh`, so this
    /// process never holds the file open for writing. A child that another
    /// test forks while a descriptor is open keeps a copy of it until it
    /// execs, and starting the script meanwhile fails with "Text file busy".
    fn write_script_without_holding_it(path: &Path, body: &str) {
        use std::io::Write;
        let mut writer = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("cat > \"$1\" && chmod 755 \"$1\"")
            .arg("sh")
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        assert!(writer.wait().unwrap().success());
    }

    #[test]
    fn selected_snes_starts_and_reports_exit_without_touching_the_game() {
        // Reads the row's link answer as a background worker does.
        let _worker = crate::storage_gate::as_worker();
        for code in [0, 7] {
            let (_dir, roots, plan, candidate) = fixture(code);
            let game = candidate.content.resolved_path.as_ref().unwrap();
            let before = std::fs::read(game).unwrap();
            let mut process = Request::offer(&plan, &candidate)
                .unwrap()
                .execute_with_roots(roots)
                .unwrap();
            let report = loop {
                if let Some(report) = process.poll() {
                    break report;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            assert_eq!(report.status.as_ref().unwrap().code(), Some(code));
            assert_eq!(exit_failure(report).is_some(), code != 0);
            assert_eq!(std::fs::read(game).unwrap(), before);
        }
    }

    #[test]
    fn changed_content_and_archive_are_refused() {
        // Reads the row's link answer as a background worker does.
        let _worker = crate::storage_gate::as_worker();
        let (_dir, roots, plan, candidate) = fixture(0);
        let request = Request::offer(&plan, &candidate).unwrap();
        std::fs::write(
            candidate.content.resolved_path.as_ref().unwrap(),
            b"changed",
        )
        .unwrap();
        assert!(request.execute_with_roots(roots).is_err());
        let (_dir, roots, plan, candidate) = fixture(0);
        let request = Request::offer(&plan, &candidate).unwrap();
        let path = candidate.content.resolved_path.as_ref().unwrap();
        let mut changed_code = std::fs::read(path).unwrap();
        changed_code[4] = 0xff;
        std::fs::write(path, changed_code).unwrap();
        assert!(request.execute_with_roots(roots).is_err());
        let (_dir, _roots, plan, mut candidate) = fixture(0);
        candidate.content.container = Some(LaunchContainerKind::Archive);
        assert!(Request::offer(&plan, &candidate).is_err());
    }

    #[test]
    fn fifo_replacing_selected_cartridge_is_refused_without_blocking() {
        // Reads the row's link answer as a background worker does.
        let _worker = crate::storage_gate::as_worker();
        let (_dir, roots, plan, candidate) = fixture(0);
        let request = Request::offer(&plan, &candidate).unwrap();
        let path = candidate.content.resolved_path.as_ref().unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(path)
                .status()
                .unwrap()
                .success()
        );
        assert!(request.execute_with_roots(roots).is_err());
    }

    #[test]
    fn selected_snes_game_reaches_blue_planning() {
        let (_dir, _roots, plan, candidate) = fixture(0);
        let game = candidate.content.resolved_path.as_ref().unwrap();
        let report =
            crate::selected_evidence_page::gather_selected_evidence_fast(game, Some("SNES"))
                .unwrap();
        let mut app = crate::tests::app_for_operation_tests();
        app.archive_context.focused = Some(game.clone());
        app.selected_evidence_ui.selected_evidence =
            crate::selected_evidence_page::SelectedEvidenceState::Ready {
                generation: 0,
                hasheous: crate::selected_evidence_page::HasheousState::Idle,
                report: Box::new(report),
            };
        let input = app.build_launch_readiness_input(None);
        assert!(matches!(
            input,
            crate::launch_readiness_page::LaunchReadinessInput::Plan { plan: actual, .. }
                if actual.platform_id == plan.platform_id && actual.game_key == plan.game_key
        ));
    }

    fn blue_input(plan: &LaunchPlan) -> LaunchReadinessInput {
        LaunchReadinessInput::Plan {
            plan: plan.clone(),
            retroarch: None,
            retroarch_scanned: true,
            standalone_scans_complete: true,
            dolphin: None,
            pcsx2: None,
            duckstation: None,
            ppsspp: None,
            rpcs3: None,
            xemu: None,
            xenia: None,
            melonds: None,
            cemu: None,
            flycast: None,
            xroar: None,
            azahar: None,
            vita3k: None,
            vice: None,
            amiga_whdload: None,
            #[cfg(target_os = "linux")]
            shadps4: None,
        }
    }

    /// Blue Play for `plan`; waits out any one-time asynchronous check.
    fn blue_play(plan: &LaunchPlan) -> GamerPlayAction {
        for _ in 0..200 {
            let action = gamer_play_action(&blue_input(plan));
            let checking = matches!(
                &action,
                GamerPlayAction::BlockedTyped(blocker)
                    if blocker.kind == GamerBlockerKind::CheckingGame
            );
            if !checking {
                return action;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the check never completed")
    }

    fn blue_request(plan: &LaunchPlan) -> Request {
        let GamerPlayAction::Launch(request) = blue_play(plan) else {
            panic!("Blue Play must offer the Snes9x launch")
        };
        let TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Snes9x(request)) = *request
        else {
            panic!("not a Snes9x request")
        };
        request
    }

    #[test]
    fn a_ready_cartridge_reaches_blue_play_with_the_local_identity_caveat() {
        let (_dir, _roots, plan, _candidate) = fixture(0);
        let GamerPlayAction::Launch(request) = blue_play(&plan) else {
            panic!("Blue Play must offer the Snes9x launch")
        };
        assert!(matches!(
            *request,
            TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Snes9x(_))
        ));
        assert_eq!(request.adapter_name(), "Snes9x");
        assert_eq!(
            request.unverified_status_label(),
            "Ready, local launch identity"
        );
        assert!(
            request
                .unverified_warnings()
                .iter()
                .any(|line| line.contains("not a DAT check"))
        );
    }

    #[test]
    fn blue_play_refuses_archives_unready_candidates_and_missing_or_wrong_identity() {
        let (_dir, _roots, plan, _candidate) = fixture(0);
        let mut archive = plan.clone();
        archive.candidates[0].content.container = Some(LaunchContainerKind::Archive);
        let mut blocked = plan.clone();
        blocked.candidates[0].readiness = LaunchReadiness::Blocked;
        let mut warned = plan.clone();
        warned.candidates[0].warnings = vec![archivefs_core::launch::LaunchWarning::new(
            archivefs_core::launch::LaunchWarningKind::FirmwarePresentUnverified,
            "test warning",
        )];
        let mut keyless = plan.clone();
        keyless.game_key = None;
        let mut wrong_platform = plan.clone();
        wrong_platform.platform_id = Some("N64".into());
        let mut wrong_adapter = plan.clone();
        wrong_adapter.candidates[0].target = LaunchTarget::Standalone {
            adapter_id: "desmume",
            profile_id: "x".into(),
            profile_path: None,
        };
        for refused in [
            archive,
            blocked,
            warned,
            keyless,
            wrong_platform,
            wrong_adapter,
        ] {
            let action = blue_play(&refused);
            assert!(
                !matches!(
                    &action,
                    GamerPlayAction::Launch(request)
                        if matches!(**request, TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Snes9x(_)))
                ),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn a_blue_built_request_runs_exits_relaunches_and_refuses_changed_files() {
        for code in [0, 7] {
            let (_dir, roots, plan, candidate) = fixture(code);
            let request = blue_request(&plan);
            let path = candidate.content.resolved_path.clone().unwrap();
            let before = std::fs::read(&path).unwrap();
            // Play, then relaunch from a clone of the same request: each start
            // rediscovers the emulator and rechecks the file.
            for _ in 0..2 {
                let mut process = request.clone().execute_with_roots(roots.clone()).unwrap();
                let report = loop {
                    if let Some(report) = process.poll() {
                        break report;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                };
                assert_eq!(report.status.as_ref().unwrap().code(), Some(code));
                assert_eq!(exit_failure(report).is_some(), code != 0);
            }
            assert_eq!(std::fs::read(&path).unwrap(), before, "game untouched");
            // A change after Play was offered is refused at click time.
            std::fs::write(&path, b"different bytes").unwrap();
            assert!(request.execute_with_roots(roots).is_err());
        }
    }

    #[test]
    fn a_missing_emulator_is_refused_at_click_time() {
        let (_dir, mut roots, plan, _candidate) = fixture(0);
        let request = blue_request(&plan);
        roots.explicit_executables.clear();
        assert!(request.execute_with_roots(roots).is_err());
    }

    #[test]
    fn only_sfc_and_smc_files_are_offered() {
        // Reads the row's link answer as a background worker does.
        let _worker = crate::storage_gate::as_worker();
        let (_dir, _roots, plan, mut candidate) = fixture(0);
        let sfc = candidate.content.resolved_path.clone().unwrap();
        for (name, offered) in [
            ("g.SMC", true),
            ("g.smc", true),
            ("g.bin", false),
            ("g.zip", false),
            ("g.fig", false),
        ] {
            let path = sfc.with_file_name(name);
            std::fs::copy(&sfc, &path).unwrap();
            candidate.content.resolved_path = Some(path);
            assert_eq!(Request::offer(&plan, &candidate).is_ok(), offered, "{name}");
        }
    }
}

#[cfg(test)]
mod save_date_tests {
    use super::*;
    use archivefs_core::launch::snes9x_saves::BesideKind;
    use std::path::PathBuf;

    const NOV_2023: i64 = 1_700_000_000; // 14 November 2023, 22:13 UTC
    const DEC_2025: i64 = 1_766_000_000; // 17 December 2025

    fn item(inside_progress: Option<i64>, is_copy: bool) -> BesideItem {
        BesideItem {
            name: "Game.srm".into(),
            kind: BesideKind::BatterySave,
            outside: PathBuf::from("/their/snes9x/Game.srm"),
            inside: PathBuf::from("/emuwiz/Game.srm"),
            replaces: true,
            incompatible: None,
            outside_modified_unix: Some(DEC_2025),
            // The moment EmuWiz copied: later than both, and never the progress.
            inside_modified_unix: Some(DEC_2025 + 86_400 * 7),
            inside_progress_unix: inside_progress,
            inside_is_copy: is_copy,
            outside_sha: "o".into(),
            inside_sha: Some("i".into()),
            outside_clock: None,
            inside_clock: None,
        }
    }

    #[test]
    fn an_old_save_imported_and_a_newer_one_still_open_marks_the_newer_one() {
        let (yours, theirs) = save_lines(&item(Some(NOV_2023), true));
        assert!(yours.ends_with("(newest)"), "{yours}");
        assert!(
            theirs.contains("a copy of your save from 14 November 2023"),
            "{theirs}"
        );
        assert!(!theirs.contains("newest"), "{theirs}");
    }

    #[test]
    fn a_game_played_since_makes_emuwizs_save_the_newest_by_its_own_date() {
        let (yours, theirs) = save_lines(&item(Some(DEC_2025 + 86_400), false));
        assert!(theirs.ends_with("(newest)"), "{theirs}");
        assert!(!yours.contains("newest"), "{yours}");
        assert!(!theirs.contains("a copy"), "{theirs}");
    }

    #[test]
    fn an_unknown_date_shows_no_newest_mark_at_all() {
        let (yours, theirs) = save_lines(&item(None, true));
        assert!(!yours.contains("newest") && !theirs.contains("newest"));
        assert!(theirs.contains("date was not recorded"), "{theirs}");
    }

    #[test]
    fn dates_read_like_people_write_them_in_local_time() {
        let plus_two = time::UtcOffset::from_hms(2, 0, 0).ok();
        let fixed = |_| plus_two;
        assert_eq!(readable_date(NOV_2023, &fixed), "15 November 2023, 00:13");
        assert_eq!(
            readable_date(NOV_2023, &|_| None),
            "14 November 2023, 22:13 (UTC)"
        );
        assert!(!readable_date(NOV_2023, &fixed).contains('T'));
    }

    #[test]
    fn each_date_uses_the_offset_of_its_own_moment_so_summer_and_winter_both_read_right() {
        // Central Europe: +1 in winter, +2 in summer. A July save read in December.
        let europe = |at: time::OffsetDateTime| {
            let summer = (4..=9).contains(&u8::from(at.month()));
            time::UtcOffset::from_hms(if summer { 2 } else { 1 }, 0, 0).ok()
        };
        let july_2025 = 1_752_000_000; // 8 July 2025, 18:40 UTC
        assert_eq!(readable_date(july_2025, &europe), "8 July 2025, 20:40");
        assert_eq!(readable_date(NOV_2023, &europe), "14 November 2023, 23:13");
    }

    #[test]
    fn a_save_a_restore_wrote_has_no_date_and_no_mark() {
        let (yours, theirs) = save_lines(&item(None, false));
        assert!(theirs.contains("date is not certain"), "{theirs}");
        assert!(!yours.contains("newest") && !theirs.contains("newest"));
    }
}
