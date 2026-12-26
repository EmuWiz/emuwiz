//! Explicit refresh and restart Undo; discovery never creates a data directory.
use super::*;
use archivefs_core::memory_card_inventory::restore_guard::{
    Ps2DiscoveryProblem, Ps2RecoveryOutcome, Ps2RestoreJournalSummary, load_ps2_restore_journal,
    ps2_card_binding,
};

#[derive(Clone, Default)]
pub(super) struct History {
    rows: Vec<Ps2RestoreJournalSummary>,
    /// Why `rows` may not be the whole inventory; empty only when it is.
    problems: Vec<Ps2DiscoveryProblem>,
    messages: Vec<String>,
}
impl History {
    /// Undo and interrupted-restore checks depend on the discovered set, so they
    /// are offered only when that set is known to be complete.
    fn incomplete(&self) -> bool {
        !self.problems.is_empty()
    }
    fn discover(dir: &Path) -> Self {
        let mut history = Self::default();
        history.refresh(dir);
        history
    }
    fn refresh(&mut self, dir: &Path) {
        let found = discover_ps2_restore_journals(dir);
        self.rows = found.records;
        self.problems = found.problems;
    }
}
fn history_id() -> egui::Id {
    egui::Id::new("ps2_restore_history_cache")
}
pub(super) fn invalidate(ui: &mut egui::Ui) {
    invalidate_context(ui.ctx());
}
pub(super) fn invalidate_context(ctx: &egui::Context) {
    ctx.data_mut(|data| data.remove::<History>(history_id()));
}
pub(super) fn cache(ctx: &egui::Context, history: History) {
    ctx.data_mut(|data| data.insert_temp(history_id(), history));
}

fn outcome_message(outcome: &Ps2RecoveryOutcome) -> String {
    match outcome {
        Ps2RecoveryOutcome::NothingToDo(_) => "No interrupted operation needs recovery.".into(),
        Ps2RecoveryOutcome::AbandonedBeforePublication | Ps2RecoveryOutcome::NotPublished => {
            "The card was not published. The backup was retained.".into()
        }
        Ps2RecoveryOutcome::ConfirmedPublished => {
            "The restored card was verified. Review Undo is available.".into()
        }
        Ps2RecoveryOutcome::UndoNotApplied => {
            "Undo had not changed the card. Review Undo is available again.".into()
        }
        Ps2RecoveryOutcome::UndoCompleted => "Undo completed before the interruption.".into(),
        Ps2RecoveryOutcome::NeedsAttention(detail) => {
            format!("Manual inspection required: {detail}")
        }
    }
}

pub(super) fn show(ui: &mut egui::Ui, advanced_mode: bool) {
    let dir = match default_ps2_restore_journal_dir() {
        Ok(dir) => dir,
        Err(error) => {
            ui.label(format!(
                "PS2 restore records cannot be located, so interrupted restores may be hidden: {}",
                psu_restore_error_message(&error)
            ));
            return;
        }
    };
    show_in(ui, advanced_mode, &dir);
}

fn show_in(ui: &mut egui::Ui, advanced_mode: bool, dir: &Path) {
    background::poll(ui.ctx());
    let Some(history) = ui.data_mut(|data| data.get_temp::<History>(history_id())) else {
        let dir = dir.to_owned();
        background::start(ui.ctx(), "Reading restore records", move || {
            background::Outcome::History(History::discover(&dir))
        });
        ui.spinner();
        ui.label("Restore records have not finished loading. Undo and recovery remain unavailable until discovery is complete.");
        return;
    };
    ui.horizontal(|ui| {
        ui.label("PS2 restore records");
        if widgets::action_button(
            ui,
            "Refresh records",
            widgets::ActionStyle::Secondary,
            !background::busy(ui.ctx()),
        )
        .clicked()
        {
            let dir = dir.to_owned();
            if background::start(ui.ctx(), "Refreshing restore records", move || {
                background::Outcome::History(History::discover(&dir))
            }) {
                invalidate(ui);
            }
        }
        if !history.incomplete()
            && history
                .rows
                .iter()
                .any(|row| row.needs_recovery && row.error.is_none())
            && widgets::action_button(
                ui,
                "Check interrupted restores",
                widgets::ActionStyle::Secondary,
                !background::busy(ui.ctx()),
            )
            .clicked()
        {
            let dir = dir.to_owned();
            let mut history = history.clone();
            if background::start(ui.ctx(), "Checking interrupted restores", move || {
                let run = {
                    let _writing = crate::save_writes::writing();
                    recover_all_interrupted_ps2_restores(&dir, unix_now())
                };
                history.messages = run
                    .outcomes
                    .into_iter()
                    .map(|(path, outcome)| {
                        format!(
                            "{}: {}",
                            path.display(),
                            match outcome {
                                Ok(outcome) => outcome_message(&outcome),
                                Err(error) => psu_restore_error_message(&error),
                            }
                        )
                    })
                    .collect();
                history.refresh(&dir);
                background::Outcome::History(history)
            }) {
                invalidate(ui);
            }
        }
    });
    let incomplete = history.incomplete();
    if incomplete {
        ui.label("Warning: the restore record list below is INCOMPLETE. Do not treat it as the full recovery inventory; interrupted or failed restores may not be shown.");
        for problem in &history.problems {
            ui.label(format!("  - {problem}"));
        }
        ui.label("Undo and the interrupted-restore check are withheld until the list is complete, because they act on this list. Nothing was deleted or changed.");
        ui.label("To continue, fix the cause (permissions or a damaged folder), or, if older records were omitted, move older restore records out of the folder yourself (EmuWiz never deletes them), then press Refresh records.");
    }
    for row in &history.rows {
        if row.undo_available || row.needs_attention || row.needs_recovery {
            widgets::path_value(ui, "Restore record", &row.path);
            if let Some(error) = &row.error {
                ui.label(format!("Damaged record: {error}"));
                ui.label("Automatic recovery and Undo are blocked for this record. Preserve the record, card and backups for independent inspection. Other records can still be reviewed.");
            } else if row.undo_available {
                if let Some(card) = &row.card_path {
                    widgets::path_value(ui, "Card", card);
                }
                if incomplete {
                    ui.label("Undo is withheld for this record while the list is INCOMPLETE.");
                } else if widgets::action_button(
                    ui,
                    "Review Undo",
                    widgets::ActionStyle::Secondary,
                    advanced_mode && !background::busy(ui.ctx()),
                )
                .clicked()
                {
                    ui.data_mut(|data| {
                        data.insert_temp(
                            psu_restore_dialog_id(),
                            PsuRestoreDialogState::UndoConfirm(row.path.clone()),
                        )
                    });
                }
            } else {
                if let Some(detail) = &row.detail {
                    ui.label(detail);
                }
                ui.label(if row.needs_attention { "Manual inspection is required. Preserve all artifacts; no card write will be attempted automatically." } else { "Interrupted operation: check its recorded state before proceeding." });
            }
        }
    }
    for message in &history.messages {
        ui.label(message);
    }
    if !background::busy(ui.ctx()) {
        cache(ui.ctx(), history);
    }
}

/// Early refusal with a readable explanation. Core repeats the check under
/// kernel leases held across publication, so this only needs the same
/// lease-backed observation (`observe_card_now`), never the strict scan alone.
pub(super) fn process_gate(card: &Path, save: &str) -> Result<(), Ps2PsuRestoreError> {
    let observer = ProcScanQuiescence::new();
    let binding = ps2_card_binding(card, save);
    if archivefs_core::memory_card_inventory::restore_guard::observe_card_now(
        &observer, &binding, card,
    ) == archivefs_core::save_snapshots::tree_restore::safety::EmulatorQuiescence::Unknown
    {
        if archivefs_core::memory_card_inventory::restore_guard::card_storage_unprotectable(card) {
            return Err(Ps2PsuRestoreError::StorageUnprotected);
        }
        let report = observer.report(&binding);
        return Err(Ps2PsuRestoreError::RecoveryRequired(format!(
            "Process inspection is incomplete. Unreadable live process IDs: {:?}. Close these processes or correct /proc access, then retry. The card was not changed.",
            report.unreadable_processes
        )));
    }
    Ok(())
}

/// What the Undo review knows about the restore-record listing. Only a cached,
/// complete discovery permits Undo; an absent cache is "unknown", never "fine".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiscoveryState {
    Complete,
    Incomplete,
    Unknown,
}

fn discovery_state(ui: &egui::Ui) -> DiscoveryState {
    match ui.data(|data| data.get_temp::<History>(history_id())) {
        None => DiscoveryState::Unknown,
        Some(history) if history.incomplete() => DiscoveryState::Incomplete,
        Some(_) => DiscoveryState::Complete,
    }
}

#[cfg(test)]
fn confirm_undo(
    ui: &mut egui::Ui,
    path: &Path,
    advanced_mode: bool,
) -> Option<PsuRestoreDialogState> {
    let journal = load_ps2_restore_journal(path).unwrap();
    confirm_undo_reviewed(ui, path, &journal, advanced_mode)
}

pub(super) fn confirm_undo_reviewed(
    ui: &mut egui::Ui,
    path: &Path,
    journal: &archivefs_core::memory_card_inventory::restore_guard::Ps2RestoreJournal,
    advanced_mode: bool,
) -> Option<PsuRestoreDialogState> {
    ui.heading("Review Undo from restore record");
    // Undo acts on the discovered record set, so it needs a known-complete
    // discovery: an open review must not outlive an incomplete one, and an
    // absent (unknown) one withholds it too.
    let state = discovery_state(ui);
    match state {
        DiscoveryState::Complete => {}
        DiscoveryState::Incomplete => {
            ui.label("Undo is withheld: the restore record list is INCOMPLETE. Fix the cause and press Refresh records first. The card was not changed.");
        }
        DiscoveryState::Unknown => {
            ui.label("Undo is unavailable until the restore records have been checked. Press Refresh records (or reopen this page), then review again. The card was not changed.");
        }
    }
    let withheld = state != DiscoveryState::Complete;
    widgets::path_value(ui, "Card", &journal.card_path);
    widgets::path_value(ui, "Verified backup", &journal.backup_path);
    ui.label(format!("Save: {}", journal.save_display_name));
    ui.label("Undo replaces the whole card with its verified pre-restore bytes. Any change since the restore blocks Undo. Close the emulator completely first.");
    if widgets::action_button(
        ui,
        "Confirm Undo",
        widgets::ActionStyle::Secondary,
        advanced_mode && !withheld && journal.phase == Ps2RestorePhase::Published,
    )
    .clicked()
        // The handler re-reads the state itself; it does not trust the button.
        && discovery_state(ui) == DiscoveryState::Complete
    {
        let path = path.to_owned();
        let expected = journal.clone();
        if background::start(
            ui.ctx(),
            "Verifying backup and undoing restore",
            move || {
                let result = execute_reviewed_undo(&path, &expected);
                background::Outcome::Restore(match result {
                    Ok(()) => PsuRestoreDialogState::Undone,
                    Err(error) => PsuRestoreDialogState::Refused(psu_restore_error_message(&error)),
                })
            },
        ) {
            invalidate(ui);
        }
    }
    None
}

fn execute_reviewed_undo(
    path: &Path,
    expected: &archivefs_core::memory_card_inventory::restore_guard::Ps2RestoreJournal,
) -> Result<(), Ps2PsuRestoreError> {
    let current = load_ps2_restore_journal(path)?;
    if serde_json::to_vec(&current)
        .map_err(|e| Ps2PsuRestoreError::JournalCorrupt(e.to_string()))?
        != serde_json::to_vec(expected)
            .map_err(|e| Ps2PsuRestoreError::JournalCorrupt(e.to_string()))?
    {
        return Err(Ps2PsuRestoreError::RecoveryRequired(
            "The restore record changed after the Undo preview. Review it again.".into(),
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        Ps2PsuRestoreError::RecoveryRequired("Restore-record location is unavailable".into())
    })?;
    if !discover_ps2_restore_journals(parent).problems.is_empty() {
        return Err(Ps2PsuRestoreError::RecoveryRequired(
            "Restore-record discovery is incomplete. Refresh and review before Undo.".into(),
        ));
    }
    process_gate(&current.card_path, &current.save_display_name)?;
    let _writing = crate::save_writes::writing();
    undo_ps2_psu_restore_guarded(path, &ProcScanQuiescence::new(), unix_now())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_outcomes_use_actionable_text() {
        assert!(outcome_message(&Ps2RecoveryOutcome::ConfirmedPublished).contains("Review Undo"));
        assert!(
            outcome_message(&Ps2RecoveryOutcome::NeedsAttention(
                "Retained artifact".into()
            ))
            .contains("Retained artifact")
        );
        assert!(outcome_message(&Ps2RecoveryOutcome::UndoCompleted).contains("completed"));
    }
    #[test]
    fn discovery_of_corrupt_synthetic_record_is_visible_and_blocks_undo() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("ps2-psu-restore-synthetic.json"),
            b"corrupt synthetic journal",
        )
        .unwrap();
        let rows = discover_ps2_restore_journals(dir.path());
        assert_eq!(rows.len(), 1);
        assert!(rows[0].error.is_some());
        assert!(!rows[0].undo_available);
    }
}

#[cfg(test)]
mod restart_tests {
    use super::*;
    use archivefs_core::memory_card_inventory::restore_guard::{FileIdentity, Ps2RestoreJournal};
    use sha2::{Digest, Sha256};

    fn render(ctx: &egui::Context, input: egui::RawInput, dir: &Path) -> egui::FullOutput {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut input = input;
        loop {
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| show_in(ui, true, dir));
            });
            if !background::busy(ctx) {
                return output;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "history worker did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
            input = egui::RawInput::default();
        }
    }

    #[test]
    fn restarted_published_record_offers_confirmation_and_discovery_is_cached() {
        let dir = tempfile::tempdir().unwrap();
        let card = dir.path().join("synthetic-card.ps2");
        let backup = dir.path().join("synthetic-backup.ps2");
        std::fs::write(&card, b"synthetic unchanged card").unwrap();
        std::fs::write(&backup, b"synthetic unchanged backup").unwrap();
        let journal = Ps2RestoreJournal {
            version: 1,
            operation_id: "synthetic".into(),
            phase: Ps2RestorePhase::Published,
            binding: ps2_card_binding(&card, "synthetic save"),
            card_path: card.clone(),
            psu_path: dir.path().join("synthetic.psu"),
            psu_sha256: "synthetic".into(),
            backup_path: backup.clone(),
            backup_sha256: Some("synthetic".into()),
            original_sha256: "synthetic".into(),
            original_size: 0,
            original_identity: FileIdentity {
                device: 0,
                inode: 0,
                size: 0,
                mtime_seconds: 0,
                mtime_nanoseconds: 0,
            },
            staged_path: None,
            staged_sha256: None,
            post_sha256: Some("synthetic".into()),
            post_identity: None,
            undo_identity: None,
            save_display_name: "synthetic save".into(),
            file_count: 1,
            detail: None,
            history: vec![(Ps2RestorePhase::Published, 1)],
            created: false,
            card_storage: None,
        };
        let path = dir.path().join("ps2-psu-restore-synthetic.json");
        let body = serde_json::to_vec(&journal).unwrap();
        let mut bytes = format!(
            "EMUWIZ-PS2-RESTORE-JOURNAL v1 sha256={}\n",
            Sha256::digest(&body)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        )
        .into_bytes();
        bytes.extend(body);
        std::fs::write(&path, bytes).unwrap();
        let ctx = egui::Context::default();
        let output = render(&ctx, egui::RawInput::default(), dir.path());
        let point = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "Review Undo" => {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                _ => None,
            })
            .expect("Published journal must show a Review Undo control after restart");
        // A later change does not cause a disk scan on every frame.
        std::fs::write(&path, b"corrupted synthetic journal").unwrap();
        for pressed in [true, false] {
            let input = egui::RawInput {
                events: vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            };
            render(&ctx, input, dir.path());
        }
        let state =
            ctx.data_mut(|data| data.get_temp::<PsuRestoreDialogState>(psu_restore_dialog_id()));
        assert!(matches!(state, Some(PsuRestoreDialogState::UndoConfirm(found)) if found == path));
        assert_eq!(std::fs::read(&card).unwrap(), b"synthetic unchanged card");
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"synthetic unchanged backup"
        );
        ctx.data_mut(|data| data.remove::<History>(history_id()));
        render(&ctx, egui::RawInput::default(), dir.path());
        let history = ctx
            .data_mut(|data| data.get_temp::<History>(history_id()))
            .unwrap();
        assert!(history.rows[0].error.is_some());
        assert!(!history.rows[0].undo_available);
    }

    #[test]
    fn restarted_unavailable_stage_is_visible_without_undo() {
        let dir = tempfile::tempdir().unwrap();
        let card = dir.path().join("synthetic-card.ps2");
        let backup = dir.path().join("synthetic-backup.ps2");
        std::fs::write(&card, b"synthetic unchanged card").unwrap();
        std::fs::write(&backup, b"synthetic unchanged card").unwrap();
        let mut journal = Ps2RestoreJournal {
            version: 1,
            operation_id: "synthetic".into(),
            phase: Ps2RestorePhase::Staged,
            binding: ps2_card_binding(&card, "synthetic save"),
            card_path: card.clone(),
            psu_path: dir.path().join("synthetic.psu"),
            psu_sha256: "synthetic".into(),
            backup_path: backup.clone(),
            backup_sha256: Some("synthetic".into()),
            original_sha256: "synthetic".into(),
            original_size: 0,
            original_identity: FileIdentity {
                device: 0,
                inode: 0,
                size: 0,
                mtime_seconds: 0,
                mtime_nanoseconds: 0,
            },
            staged_path: None,
            staged_sha256: None,
            post_sha256: Some("synthetic".into()),
            post_identity: None,
            undo_identity: None,
            save_display_name: "synthetic save".into(),
            file_count: 1,
            detail: None,
            history: vec![(Ps2RestorePhase::Staged, 1)],
            created: false,
            card_storage: None,
        };
        let stage = dir.path().join(".emuwiz-ps2-stage-synthetic.tmp");
        std::os::unix::fs::symlink(&stage, &stage).unwrap();
        journal.staged_path = Some(stage.clone());
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::symlink_metadata(&card).unwrap();
        journal.original_size = metadata.len();
        journal.original_identity = FileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            mtime_seconds: metadata.mtime(),
            mtime_nanoseconds: metadata.mtime_nsec(),
        };
        journal.original_sha256 = Sha256::digest(std::fs::read(&backup).unwrap())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let path = dir.path().join("ps2-psu-restore-synthetic.json");
        let body = serde_json::to_vec(&journal).unwrap();
        let mut bytes = format!(
            "EMUWIZ-PS2-RESTORE-JOURNAL v1 sha256={}\n",
            Sha256::digest(&body)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        )
        .into_bytes();
        bytes.extend(body);
        std::fs::write(&path, bytes).unwrap();
        let receipt = std::fs::read(&path).unwrap();
        assert!(matches!(
            archivefs_core::memory_card_inventory::restore_guard::recover_ps2_psu_restore(&path, 2)
                .unwrap(),
            Ps2RecoveryOutcome::NeedsAttention(_)
        ));
        for _ in 0..2 {
            let ctx = egui::Context::default();
            let output = render(&ctx, egui::RawInput::default(), dir.path());
            let history = ctx
                .data_mut(|data| data.get_temp::<History>(history_id()))
                .unwrap();
            assert!(history.rows[0].needs_attention && history.rows[0].needs_recovery);
            assert!(!history.rows[0].undo_available);
            let texts: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                    _ => None,
                })
                .collect();
            assert!(!texts.contains(&"Review Undo"));
            assert!(
                texts
                    .iter()
                    .any(|text| text.contains("Unsupported recovery artifact"))
            );
            assert_eq!(std::fs::read(&path).unwrap(), receipt);
            assert_eq!(std::fs::read(&card).unwrap(), b"synthetic unchanged card");
            assert!(std::fs::symlink_metadata(&stage).unwrap().is_symlink());
        }
    }

    #[test]
    fn viewing_missing_history_does_not_create_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-history");
        render(
            &egui::Context::default(),
            egui::RawInput::default(),
            &missing,
        );
        assert!(!missing.exists());
    }
}

#[cfg(test)]
mod discovery_tests;
