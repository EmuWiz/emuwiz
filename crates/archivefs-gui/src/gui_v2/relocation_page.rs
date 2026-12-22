//! "Move a game between library folders": the Blue view of the Ouroboros
//! relocation engine (`archivefs_core::transform`).
//!
//! Every change is one plan the person previewed and then confirmed here:
//! moving a game, undoing a move, and permanently removing the originals a
//! move to another drive kept ("Free up space"). Finishing or reversing an
//! interrupted operation is also only done when asked. The engine re-proves
//! everything before each step; this page decides nothing about safety. Only
//! a verified Complete transaction is ever shown in the success colour.

use eframe::egui;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use archivefs_core::transform::{
    self, Context, LibraryApproval, Plan, PlanKind, Preview, Retained, TxnState,
};

const REMOVAL_WARNING: &str = "This permanently deletes the original copies. Undo of these moves ends: Undo works by \
putting the kept original back. You may still be able to move a game back as a new move.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    /// Verified Complete only.
    Success,
    /// Rolled back cleanly: nothing changed.
    Neutral,
    /// Needs a person: retained residue, interrupted, blocked.
    Warning,
    /// The journal cannot be trusted.
    Danger,
}

/// The single place that decides how a state looks. Only `Complete` may be
/// green; every unfinished or uncertain state is a warning or worse.
pub(super) fn presentation(state: &TxnState) -> (&'static str, Tone) {
    let tone = match state {
        TxnState::Complete => Tone::Success,
        TxnState::Compensated { residue } if residue.is_empty() => Tone::Neutral,
        TxnState::Compensated { .. } => Tone::Warning,
        TxnState::Blocked { .. } | TxnState::Interrupted { .. } | TxnState::Running => {
            Tone::Warning
        }
        TxnState::Corrupt { .. } => Tone::Danger,
    };
    (state.label(), tone)
}

fn colour(ui: &egui::Ui, tone: Tone) -> egui::Color32 {
    let v = ui.visuals();
    match tone {
        Tone::Success => egui::Color32::from_rgb(0x2e, 0x9e, 0x5b),
        Tone::Neutral => v.text_color(),
        Tone::Warning => v.warn_fg_color,
        Tone::Danger => v.error_fg_color,
    }
}

#[derive(Clone, Debug)]
pub(super) struct Row {
    pub id: String,
    pub state: TxnState,
    pub plan: Option<Plan>,
    /// For a completed move: whether Undo is possible, or why not.
    pub undo: Option<Result<(), String>>,
    pub undone_by: Option<String>,
    pub released_by: Option<String>,
    /// For a removal: the space it freed.
    pub freed: Option<u64>,
}

struct Listing {
    rows: Vec<Row>,
    retained: Vec<Retained>,
}

enum Message {
    Preview(Box<Result<Preview, String>>),
    Rows(Result<Listing, String>),
    Plans(Vec<Result<Plan, String>>),
    Ran(Vec<(String, bool)>),
}

/// What waits for the person's confirmation.
enum Confirm {
    /// What to run, and what could not be planned.
    Plans(Vec<Plan>, Vec<String>),
    /// The interrupted operation's own plan, as shown.
    Recover(Option<Box<Plan>>),
}

#[derive(Default)]
pub(super) struct State {
    source: String,
    destination: String,
    preview: Option<Result<Preview, String>>,
    listing: Option<Result<Listing, String>>,
    confirm: Option<Confirm>,
    selected: BTreeSet<String>,
    /// What the last action did: text, and whether it was a verified success.
    outcome: Vec<(String, bool)>,
    doing: Option<&'static str>,
    stop: Arc<AtomicBool>,
    can_stop: bool,
    removing: bool,
    rx: Option<mpsc::Receiver<Message>>,
    library_changed: bool,
    /// Tests only: another journal folder.
    journals: Option<PathBuf>,
}

impl State {
    /// Whether an operation may have moved games since this was last asked.
    pub(super) fn take_library_changed(&mut self) -> bool {
        std::mem::take(&mut self.library_changed)
    }

    pub(super) fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        match rx.try_recv() {
            Ok(m) => {
                self.doing = None;
                self.rx = None;
                match m {
                    Message::Preview(p) => self.preview = Some(*p),
                    Message::Rows(r) => {
                        if let Ok(l) = &r {
                            self.selected
                                .retain(|id| l.retained.iter().any(|x| x.txn_id == *id));
                        }
                        self.listing = Some(r);
                    }
                    Message::Plans(results) => {
                        let (mut plans, mut refused) = (Vec::new(), Vec::new());
                        for r in results {
                            match r {
                                Ok(plan) => plans.push(plan),
                                Err(why) => refused.push(why),
                            }
                        }
                        if plans.is_empty() {
                            self.outcome = refused.into_iter().map(|why| (why, false)).collect();
                        } else {
                            self.confirm = Some(Confirm::Plans(plans, refused));
                        }
                    }
                    Message::Ran(results) => {
                        self.outcome = results;
                        self.preview = None;
                        self.listing = None;
                        self.library_changed = true;
                    }
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.doing = None;
                self.rx = None;
                self.listing = None;
                self.library_changed = true;
                self.outcome = vec![(
                    "The operation stopped unexpectedly; check the list below.".into(),
                    false,
                )];
            }
        }
    }

    fn busy(&self) -> bool {
        self.doing.is_some()
    }

    fn spawn(
        &mut self,
        ctx: &egui::Context,
        doing: &'static str,
        job: impl FnOnce() -> Message + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        self.doing = Some(doing);
        self.can_stop = false;
        self.rx = Some(rx);
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }

    fn journals(&self) -> Result<PathBuf, String> {
        match &self.journals {
            Some(j) => Ok(j.clone()),
            None => transform::default_journal_root().map_err(|e| e.to_string()),
        }
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        let root = self.journals();
        self.spawn(ctx, "Reading the list of moves", move || {
            Message::Rows(root.map(load))
        });
    }

    /// Runs plans the person confirmed, one after another; a plan that is
    /// refused or stops does not stop the others.
    fn run_plans(&mut self, ctx: &egui::Context, plans: Vec<Plan>) {
        let root = self.journals();
        self.outcome.clear();
        self.stop = Arc::new(AtomicBool::new(false));
        let stop = self.stop.clone();
        self.removing = plans
            .iter()
            .any(|p| matches!(p.kind, PlanKind::Release { .. }));
        let doing = match plans.first().map(|p| &p.kind) {
            Some(PlanKind::Undo { .. }) => "Undoing the move",
            Some(PlanKind::Release { .. }) => "Verifying and removing kept originals",
            _ => "Moving the game",
        };
        self.spawn(ctx, doing, move || {
            let root = match root {
                Ok(root) => root,
                Err(e) => return Message::Ran(vec![(e, false)]),
            };
            let mut freed = 0;
            let mut out: Vec<(String, bool)> = plans
                .iter()
                .map(|plan| {
                    if stop.load(Ordering::SeqCst) {
                        return (format!("{}: not started", title(plan)), false);
                    }
                    let digest = transform::plan_digest(plan);
                    let mut context =
                        Context::new(&root).with_approval(LibraryApproval::of_plan(&digest));
                    context.cancel = Some(&stop);
                    let result = match plan.kind {
                        PlanKind::Undo { .. } => transform::apply_undo(&context, plan, &digest),
                        _ => transform::apply(&context, plan, &digest),
                    };
                    let bytes = transform::reclaimed(&context, &plan.txn_id).unwrap_or(0);
                    freed += bytes;
                    describe(plan, result)
                })
                .collect();
            if plans
                .iter()
                .any(|p| matches!(p.kind, PlanKind::Release { .. }))
            {
                out.push((format!("Space freed: {}", size(freed)), freed > 0));
            }
            Message::Ran(out)
        });
        self.can_stop = true;
    }

    fn recover(&mut self, ctx: &egui::Context, plan: Plan) {
        let root = self.journals();
        self.outcome.clear();
        self.spawn(ctx, "Recovering", move || {
            let run = || -> Result<(TxnState, Option<Plan>), String> {
                let root = root?;
                let approval = LibraryApproval::of_plan(&transform::plan_digest(&plan));
                let context = Context::new(&root).with_approval(approval);
                let id = &plan.txn_id;
                let state = transform::recover(&context, id).map_err(|e| e.to_string())?;
                Ok((state, transform::status(&context, id).1))
            };
            Message::Ran(vec![match run() {
                Ok((state, Some(plan))) => describe(&plan, Ok(state)),
                Ok((state, None)) => (state.label().into(), false),
                Err(e) => (format!("Recovery did not start: {e}"), false),
            }])
        });
    }
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} bytes")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn title(plan: &Plan) -> String {
    let name = plan
        .source_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let what = match plan.kind {
        PlanKind::Relocate => "Move",
        PlanKind::Undo { .. } => "Undo of a move",
        PlanKind::Release { .. } => "Removal of kept originals",
    };
    format!("{what}: {name}")
}

fn describe(plan: &Plan, result: Result<TxnState, transform::EngineError>) -> (String, bool) {
    match result {
        Ok(state) => {
            let why = match &state {
                TxnState::Blocked { reason, .. } | TxnState::Corrupt { reason } => {
                    format!(" ({reason})")
                }
                _ => String::new(),
            };
            (
                format!("{}: {}{why}", title(plan), state.label()),
                state.is_success(),
            )
        }
        Err(e) => (format!("{}: {e}", title(plan)), false),
    }
}

fn load(root: PathBuf) -> Listing {
    let ctx = Context::new(root);
    let all = transform::list(&ctx);
    let target_of = |wanted: &str, undo: bool| {
        all.iter().find_map(|(id, state, plan)| {
            let of = match &plan.as_ref()?.kind {
                PlanKind::Undo { of_txn, .. } if undo => of_txn,
                PlanKind::Release { of_txn, .. } if !undo => of_txn,
                _ => return None,
            };
            (of == wanted && *state == TxnState::Complete).then(|| id.clone())
        })
    };
    let rows = all
        .iter()
        .map(|(id, state, plan)| {
            let moved = *state == TxnState::Complete
                && plan
                    .as_ref()
                    .is_some_and(|p| matches!(p.kind, PlanKind::Relocate));
            let undone_by = moved.then(|| target_of(id, true)).flatten();
            let released_by = moved.then(|| target_of(id, false)).flatten();
            let undo = (moved && undone_by.is_none() && released_by.is_none())
                .then(|| transform::undo_available(&ctx, id));
            Row {
                id: id.clone(),
                state: state.clone(),
                plan: plan.clone(),
                undo,
                undone_by,
                released_by,
                freed: transform::reclaimed(&ctx, id),
            }
        })
        .collect();
    Listing {
        rows,
        retained: transform::retained(&ctx),
    }
}

fn run_preview(sources: Vec<PathBuf>, destination: PathBuf) -> Result<Preview, String> {
    let path = archivefs_core::default_database_path().map_err(|e| e.to_string())?;
    let db = archivefs_core::Database::open_read_only(&path).map_err(|e| e.to_string())?;
    Ok(transform::plan_relocation_of(&db, &sources, &destination))
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut State) {
    state.poll();
    if state.busy() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
    if state.listing.is_none() && !state.busy() {
        state.refresh(ui.ctx());
    }
    ui.label(
        "Move a game to another library folder, on the same drive or a different one. A CUE, GDI \
         or M3U brings its whole set, and progress RetroArch keeps beside the game goes with it. A \
         move to another drive copies and verifies every byte, then keeps the original until you \
         free up its space.",
    );
    ui.add_space(6.0);
    if let Some(doing) = state.doing {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(format!("{doing}…"));
            let label = if state.removing {
                "Stop (what was already deleted stays deleted)"
            } else {
                "Stop and put everything back"
            };
            if state.can_stop && ui.button(label).clicked() {
                state.stop.store(true, Ordering::SeqCst);
            }
        });
        if state.can_stop && state.stop.load(Ordering::SeqCst) {
            ui.small(
                "Stopping at the next safe point. What cannot be reversed is finished instead.",
            );
        }
    }
    for (text, ok) in &state.outcome {
        let tone = if *ok { Tone::Success } else { Tone::Warning };
        ui.colored_label(colour(ui, tone), text);
    }
    if state.confirm.is_some() && !state.busy() {
        confirm_card(ui, state);
        return;
    }
    inputs(ui, state);
    match &state.preview {
        None => {}
        Some(Err(e)) => {
            ui.colored_label(ui.visuals().error_fg_color, format!("Preview failed: {e}"));
        }
        Some(Ok(p)) => {
            let include = preview_card(ui, p);
            if include && !state.busy() {
                for other in &p.other_discs {
                    state.source.push('\n');
                    state.source.push_str(&other.to_string_lossy());
                }
                state.preview = None;
                preview(ui, state);
            }
        }
    }
    ui.separator();
    let listing = match state.listing.take() {
        None => {
            ui.label("Reading the list of moves…");
            return;
        }
        Some(l) => l,
    };
    match &listing {
        Err(e) => {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("The list of moves is unavailable: {e}"),
            );
        }
        Ok(l) => {
            retained_section(ui, state, &l.retained);
            ui.separator();
            ui.horizontal(|ui| {
                ui.heading("Moves");
                if ui
                    .add_enabled(!state.busy(), egui::Button::new("Refresh"))
                    .clicked()
                {
                    state.refresh(ui.ctx());
                }
            });
            if l.rows.is_empty() {
                ui.label("No game has been moved yet.");
            }
            for row in &l.rows {
                row_card(ui, state, row);
            }
        }
    }
    state.listing = Some(listing);
}

fn sources(text: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let path = PathBuf::from(line);
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

fn preview(ui: &egui::Ui, state: &mut State) {
    let files = sources(&state.source);
    let to = PathBuf::from(state.destination.trim());
    state.outcome.clear();
    state.spawn(
        ui.ctx(),
        "Reading the game and checking the drives",
        move || Message::Preview(Box::new(run_preview(files, to))),
    );
}

fn inputs(ui: &mut egui::Ui, state: &mut State) {
    let before = (state.source.clone(), state.destination.clone());
    egui::Grid::new("relocation_inputs")
        .num_columns(3)
        .show(ui, |ui| {
            ui.label("Game files (one per line)");
            ui.add_enabled(
                state.doing.is_none(),
                egui::TextEdit::multiline(&mut state.source).desired_rows(2),
            );
            let clicked = ui
                .add_enabled(!state.busy(), egui::Button::new("Choose…"))
                .clicked();
            if let Some(files) = crate::ui::picker::Dialog::new()
                .unless(state.busy())
                .set_title("Choose a game, or every disc of one game")
                .pick_files_if(ui.ctx(), clicked)
            {
                state.source = files
                    .iter()
                    .map(|f| f.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            ui.end_row();
            ui.label("Move to folder");
            ui.add_enabled(
                state.doing.is_none(),
                egui::TextEdit::singleline(&mut state.destination),
            );
            let pick_clicked = ui
                .add_enabled(!state.busy(), egui::Button::new("Choose…"))
                .clicked();
            if let Some(dir) = crate::ui::picker::Dialog::new()
                .unless(state.busy())
                .set_title("Choose a folder in one of your game libraries")
                .pick_folder_if(ui.ctx(), pick_clicked)
            {
                state.destination = dir.to_string_lossy().into_owned();
            }
            ui.end_row();
        });
    // A preview only ever describes what is in the boxes.
    if before != (state.source.clone(), state.destination.clone()) {
        state.preview = None;
    }
    ui.horizontal(|ui| {
        let ready = !state.busy()
            && !sources(&state.source).is_empty()
            && !state.destination.trim().is_empty();
        if ui
            .add_enabled(ready, egui::Button::new("Preview (changes nothing)"))
            .clicked()
        {
            preview(ui, state);
        }
        let plan = match &state.preview {
            Some(Ok(p)) => p.plan.clone(),
            _ => None,
        };
        if ui
            .add_enabled(!state.busy() && plan.is_some(), egui::Button::new("Move…"))
            .on_disabled_hover_text("Preview the move first; it must have nothing blocking it.")
            .clicked()
            && let Some(plan) = plan
        {
            state.confirm = Some(Confirm::Plans(vec![plan], Vec::new()));
        }
    });
}

/// What one plan does, with where its files are.
fn show_plan(ui: &mut egui::Ui, plan: &Plan) {
    ui.strong(title(plan));
    if !matches!(plan.kind, PlanKind::Release { .. }) {
        for m in plan.members() {
            ui.small(format!(
                "{} to {}",
                m.source_path.display(),
                m.destination_path.display()
            ));
        }
    }
    for e in &plan.effects {
        ui.small(format!("• {e}"));
    }
}

fn confirm_card(ui: &mut egui::Ui, state: &mut State) {
    let mut go = false;
    let mut cancel = false;
    ui.group(|ui| match state.confirm.as_ref() {
        Some(Confirm::Plans(plans, refused)) => {
            for why in refused {
                ui.colored_label(ui.visuals().warn_fg_color, format!("Not included: {why}"));
            }
            let removal = plans
                .iter()
                .any(|p| matches!(p.kind, PlanKind::Release { .. }));
            for plan in plans {
                show_plan(ui, plan);
            }
            if removal {
                ui.colored_label(ui.visuals().error_fg_color, REMOVAL_WARNING);
            }
            let label = match plans.first().map(|p| &p.kind) {
                Some(PlanKind::Release { .. }) => "Permanently delete these originals",
                Some(PlanKind::Undo { .. }) => "Undo this move",
                _ => "Move this game",
            };
            ui.horizontal(|ui| {
                cancel = ui.button("Cancel").clicked();
                go = ui.button(label).clicked();
            });
        }
        Some(Confirm::Recover(plan)) => {
            let removal = plan
                .as_ref()
                .is_some_and(|p| matches!(p.kind, PlanKind::Release { .. }));
            ui.strong("Finish or reverse this interrupted operation?");
            ui.label(
                "Everything is checked again first. If it cannot be finished safely it is put \
                     back; if it cannot be put back safely, it stops and nothing else is changed.",
            );
            if let Some(plan) = plan {
                show_plan(ui, plan);
            }
            if removal {
                ui.colored_label(ui.visuals().error_fg_color, REMOVAL_WARNING);
            }
            ui.horizontal(|ui| {
                cancel = ui.button("Cancel").clicked();
                go = ui
                    .add_enabled(
                        plan.is_some(),
                        egui::Button::new(if removal {
                            "Finish permanently deleting these originals"
                        } else {
                            "Recover"
                        }),
                    )
                    .clicked();
            });
        }
        None => {}
    });
    if cancel {
        state.confirm = None;
    } else if go {
        match state.confirm.take() {
            Some(Confirm::Plans(plans, _)) => state.run_plans(ui.ctx(), plans),
            Some(Confirm::Recover(Some(plan))) => state.recover(ui.ctx(), *plan),
            Some(Confirm::Recover(None)) | None => {}
        }
    }
}

fn retained_section(ui: &mut egui::Ui, state: &mut State, retained: &[Retained]) {
    ui.heading("Kept originals");
    if retained.is_empty() {
        ui.label("No originals are being kept.");
        return;
    }
    let total: u64 = retained.iter().map(|r| r.reclaimable).sum();
    ui.label(format!(
        "{} move(s) still keep their original copies, taking {} in total. They are kept until you remove them.",
        retained.len(),
        size(total)
    ));
    for r in retained {
        ui.group(|ui| {
            let mut on = state.selected.contains(&r.txn_id);
            if ui
                .checkbox(
                    &mut on,
                    format!(
                        "{} ({})",
                        r.name,
                        size(r.reclaimable)
                    ),
                )
                .changed()
            {
                if on {
                    state.selected.insert(r.txn_id.clone());
                } else {
                    state.selected.remove(&r.txn_id);
                }
            }
            match &r.game {
                Some(game) => {
                    ui.small(format!("Now at {}", game.display()));
                }
                None => {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "EmuWiz no longer knows where this game is. Scan your library, then choose the game (every disc) to verify it.",
                    );
                }
            }
            let pick_clicked = r.game.is_none()
                && ui
                    .add_enabled(!state.busy(), egui::Button::new("Find this game…"))
                    .clicked();
            if let Some(files) = crate::ui::picker::Dialog::new().of(&r.txn_id).unless(state.busy())
                    .set_title("Choose the game where it is now")
                    .pick_files_if(ui.ctx(), pick_clicked)
            {
                let id = r.txn_id.clone();
                let root = state.journals();
                state.outcome.clear();
                state.spawn(ui.ctx(), "Checking every file before removal", move || {
                    Message::Plans(vec![root.and_then(|root| {
                        transform::plan_release_at(&Context::new(root), &id, &files)
                    })])
                });
            }
            for (path, bytes) in &r.files {
                ui.small(format!("Original kept at {} ({})", path.display(), size(*bytes)));
            }
        });
    }
    let chosen: u64 = retained
        .iter()
        .filter(|r| state.selected.contains(&r.txn_id))
        .map(|r| r.reclaimable)
        .sum();
    if ui
        .add_enabled(
            !state.busy() && !state.selected.is_empty(),
            egui::Button::new(format!("Free up space ({})…", size(chosen))),
        )
        .on_hover_text("Checks every file first, then shows exactly what would be removed.")
        .clicked()
    {
        let ids: Vec<String> = state.selected.iter().cloned().collect();
        plan_in_background(
            ui,
            state,
            "Checking every file before removal",
            ids,
            transform::plan_release,
        );
    }
}

fn plan_in_background(
    ui: &egui::Ui,
    state: &mut State,
    doing: &'static str,
    ids: Vec<String>,
    planner: fn(&Context<'_>, &str) -> Result<Plan, String>,
) {
    let root = state.journals();
    state.outcome.clear();
    state.spawn(ui.ctx(), doing, move || {
        Message::Plans(match root {
            Ok(root) => {
                let ctx = Context::new(root);
                ids.iter().map(|id| planner(&ctx, id)).collect()
            }
            Err(e) => vec![Err(e)],
        })
    });
}

fn preview_card(ui: &mut egui::Ui, p: &Preview) -> bool {
    ui.group(|ui| {
        ui.strong(format!("{} to {}", p.source.display(), p.destination.display()));
        if let Some(s) = p.strategy {
            ui.label(match s {
                transform::Strategy::AtomicRename => "Same drive: one rename that never overwrites.",
                transform::Strategy::CopyVerifyRetire => {
                    "Different drives: copy to a private folder, verify every byte, publish without \
                     overwriting, update the library, then keep the original."
                }
            });
        }
        if let Some(d) = &p.dependencies {
            ui.label(format!(
                "Dependencies: {} established, {} unknown (unknown never counts as none)",
                d.edges, d.unknowns
            ));
        }
        for e in &p.effects {
            ui.small(format!("• {e}"));
        }
        if p.blockers.is_empty() {
            ui.label(format!(
                "Ready. Plan digest {}",
                p.digest.as_deref().unwrap_or("-")
            ));
        } else {
            for b in &p.blockers {
                ui.colored_label(ui.visuals().warn_fg_color, format!("Blocked: {b}"));
            }
        }
        !p.other_discs.is_empty() && ui.button("Include the other discs").clicked()
    })
    .inner
}

fn row_card(ui: &mut egui::Ui, state: &mut State, row: &Row) {
    let (label, tone) = presentation(&row.state);
    ui.group(|ui| {
        ui.horizontal(|ui| {
            ui.colored_label(colour(ui, tone), label);
            ui.small(&row.id);
        });
        if let Some(p) = &row.plan {
            ui.label(match p.kind {
                PlanKind::Release { .. } => title(p),
                _ => format!(
                    "{}, from {} to {}",
                    title(p),
                    p.source_path.display(),
                    p.destination_path.display()
                ),
            });
            for c in &p.companions {
                ui.small(format!("with {}", c.source_path.display()));
            }
        }
        if let Some(bytes) = row.freed {
            ui.small(format!("Space freed: {}", size(bytes)));
        }
        let mut recover = false;
        match &row.state {
            TxnState::Blocked {
                reason, safe_facts, ..
            } => {
                ui.small(format!("Why: {reason}"));
                for f in safe_facts {
                    ui.small(format!("Known: {f}"));
                }
                recover = true;
            }
            TxnState::Interrupted { .. } => {
                ui.small(
                    "Interrupted. Recovery will resume or reverse it; nothing is assumed finished.",
                );
                recover = true;
            }
            TxnState::Compensated { residue } => {
                for r in residue {
                    ui.small(format!("Kept for review (not deleted): {}", r.display()));
                }
            }
            TxnState::Corrupt { reason } => {
                ui.small(format!(
                    "The journal cannot be trusted ({reason}). Nothing will act on it."
                ));
            }
            _ => {}
        }
        if recover
            && ui
                .add_enabled(!state.busy(), egui::Button::new("Recover…"))
                .clicked()
        {
            state.confirm = Some(Confirm::Recover(row.plan.clone().map(Box::new)));
        }
        if let Some(by) = &row.undone_by {
            ui.small(format!("Undone by {by}"));
        }
        if row.released_by.is_some() {
            ui.small(
                "Its kept originals were permanently removed, so Undo has ended. You can move the game back as a new move.",
            );
        }
        match &row.undo {
            Some(Ok(())) => {
                if ui
                    .add_enabled(!state.busy(), egui::Button::new("Undo…"))
                    .clicked()
                {
                    plan_in_background(
                        ui,
                        state,
                        "Checking that the move can be undone",
                        vec![row.id.clone()],
                        transform::plan_undo,
                    );
                }
            }
            Some(Err(why)) => {
                ui.small(format!("Undo is not available: {why}"));
            }
            None => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_is_ever_green() {
        let states = [
            TxnState::Complete,
            TxnState::Compensated { residue: vec![] },
            TxnState::Compensated {
                residue: vec!["/x".into()],
            },
            TxnState::Blocked {
                step: 3,
                reason: "r".into(),
                safe_facts: vec![],
            },
            TxnState::Running,
            TxnState::Interrupted { last: None },
            TxnState::Corrupt { reason: "c".into() },
        ];
        for s in &states {
            let (_, tone) = presentation(s);
            assert_eq!(tone == Tone::Success, *s == TxnState::Complete, "{s:?}");
        }
        assert_eq!(
            presentation(&states[2]).1,
            Tone::Warning,
            "retained residue needs review"
        );
        assert_eq!(presentation(&states[6]).1, Tone::Danger);
    }

    #[test]
    fn removal_says_what_it_ends_and_sizes_are_readable() {
        assert!(REMOVAL_WARNING.contains("permanently deletes"));
        assert!(REMOVAL_WARNING.contains("Undo of these moves ends"));
        assert!(REMOVAL_WARNING.contains("move a game back"));
        assert_eq!(size(512), "512 bytes");
        assert_eq!(size(3 << 30), "3.0 GiB");
    }

    #[test]
    fn picked_files_are_one_per_line_without_repeats() {
        assert_eq!(
            sources(" /a/Disc 1.cue \n\n/a/Disc 2.cue\n/a/Disc 1.cue"),
            [PathBuf::from("/a/Disc 1.cue"), "/a/Disc 2.cue".into()]
        );
    }

    /// Drives the page with no window: nothing runs until it is confirmed,
    /// and a finished worker's results replace the preview.
    #[test]
    fn nothing_runs_before_it_is_confirmed() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = State {
            journals: Some(dir.path().join("transform-journals-v1")),
            confirm: Some(Confirm::Recover(None)),
            ..State::default()
        };
        for _ in 0..3 {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut state));
            });
            while let Some(rx) = state.rx.take() {
                let (tx, again) = mpsc::channel();
                tx.send(rx.recv().unwrap()).unwrap();
                state.rx = Some(again);
                state.poll();
            }
        }
        assert!(matches!(state.confirm, Some(Confirm::Recover(_))));
        assert!(state.outcome.is_empty());
        assert!(!dir.path().join("transform-journals-v1").exists());
    }
}
