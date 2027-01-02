//! Explicit, asynchronous read-only review; no action dispatches a publisher.
use super::*;
use archivefs_core::emulator_update::{QuiescenceEvidence, probe_executable_quiescence};
use archivefs_core::managed_emulator_install::beside::{
    BesideChoiceChange, BesideProfile, beside_program, install_beside_with, install_event,
    record_beside_event, record_recovery, recover_beside_by_emulator, registered_beside,
    undo_beside, undo_choice_change, undo_event, undo_preview,
};
use archivefs_core::managed_emulator_install::review::{
    AppImageInstallReview, COMPATIBILITY, review_appimage_install,
};

/// Said while the look at interrupted installs is still running.
const CHECKING_EARLIER: &str =
    "EmuWiz is still checking an earlier installation. Try again in a moment.";

/// What Play uses now, said once the undo is done (History keeps it too).
fn play_after_undo(change: &BesideChoiceChange) -> String {
    match change {
        BesideChoiceChange::Unchanged => "Play keeps using what it used before.".to_string(),
        BesideChoiceChange::WentBack(to) => format!("Play went back to {to}."),
        BesideChoiceChange::Cleared => "Play follows its usual rule again.".to_string(),
    }
}

/// An Undo that was refused, or that stopped after it had begun.
fn undo_failed_sentence(untouched: bool, why: &str) -> String {
    if untouched {
        format!("Nothing was removed ({why}).")
    } else {
        format!("The Undo did not finish ({why}). EmuWiz checks it again when you next start it.")
    }
}

impl EmulatorDownloadPageState {
    pub(super) fn start_side_by_side(
        &mut self,
        id: String,
        artifact: Option<PathBuf>,
        context: egui::Context,
    ) {
        if self.task.is_some() {
            return;
        }
        let Some(spec) = emulator_download_spec(&id)
            .filter(|s| s.distribution == EmulatorDistribution::GithubAppImage)
        else {
            return;
        };
        let key = spec.id;
        let (sender, receiver) = mpsc::channel();
        self.task = Some((id, receiver));
        self.side_by_side_busy = true;
        self.side_by_side_reviews.remove(key);
        thread::spawn(move || {
            let result = (|| {
                let root = managed_root()?;
                let transport = HttpsEmulatorDownloadTransport::new();
                let plan = resolve_download_plan(
                    &root,
                    spec,
                    &transport,
                    &EmulatorDownloadOptions::default(),
                )
                .map_err(|e| e.to_string())?;
                Ok(review_appimage_install(&root, &plan, artifact.as_deref()))
            })();
            let _ = sender.send(TaskResult::SideBySide(Box::new(result)));
            context.request_repaint();
        });
    }

    /// Once, when EmuWiz starts: an install beside that was interrupted is
    /// finished or removed, and the list of copies is read. It reads whole
    /// programs and may delete a copy, so it runs on a worker.
    pub(super) fn recover_beside_at_start(&mut self, context: &egui::Context) {
        self.beside_recovered = true;
        let Ok(root) = managed_root() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.beside_recovery = Some(receiver);
        let context = context.clone();
        let work = move || {
            let found = recover_beside_by_emulator(&root);
            // History first: nothing is lost when the person has left the page.
            record_recovery(&root, &found);
            let _ = sender.send(found);
            context.request_repaint();
        };
        // Page tests look at the very next frame.
        if cfg!(test) {
            work();
        } else {
            thread::spawn(work);
        }
    }

    /// Takes the finished look at interrupted installs, once.
    pub(super) fn poll_beside_recovery(&mut self, context: &egui::Context) {
        let Some(receiver) = &self.beside_recovery else {
            return;
        };
        let found = match receiver.try_recv() {
            Ok(found) => found,
            Err(TryRecvError::Empty) => {
                context.request_repaint_after(Duration::from_millis(120));
                return;
            }
            Err(TryRecvError::Disconnected) => {
                self.beside_message = Some(
                    "EmuWiz could not finish checking earlier installations. It checks again at the next start."
                        .into(),
                );
                Vec::new()
            }
        };
        self.beside_recovery = None;
        if self.beside_message.as_deref() == Some(CHECKING_EARLIER) {
            self.beside_message = None;
        }
        for (emulator_id, name, what) in found {
            let (outcome, sentence) = match what {
                BesideRecovery::Finished => (
                    BesideRecoveryKind::InstallFinished,
                    "An installation beside your emulator that was interrupted has been finished."
                        .to_string(),
                ),
                BesideRecovery::RolledBack => (
                    BesideRecoveryKind::InstallRemoved,
                    "An installation beside your emulator that was interrupted has been removed. Nothing of yours was changed."
                        .to_string(),
                ),
                BesideRecovery::UndoFinished => (
                    BesideRecoveryKind::UndoFinished,
                    "An undo that was interrupted has been finished.".to_string(),
                ),
                BesideRecovery::NeedsAttention(why) => (
                    BesideRecoveryKind::LeftAsItWas,
                    format!("EmuWiz left {name} as it is: {why}."),
                ),
            };
            self.beside_recovery_notes.push(BesideRecoveryNote {
                emulator_id,
                outcome,
                sentence,
            });
        }
        self.refresh_beside_copies();
    }

    /// The last sentence about a copy beside is out of date once something
    /// else is done on the page.
    pub(crate) fn clear_beside_message(&mut self) {
        self.beside_message = None;
    }

    pub(crate) fn refresh_beside_copies(&mut self) {
        self.beside_copies = managed_root()
            .map(|root| registered_beside(&root))
            .unwrap_or_default();
        self.beside_listed = match managed_root() {
            Ok(root) => self
                .beside_copies
                .iter()
                .map(|c| {
                    let program = beside_program(&root, c);
                    BesideCopy {
                        emulator_id: c.emulator_id.clone(),
                        install_id: c.install_id.clone(),
                        version: c.version.clone(),
                        profile: c.profile,
                        undo_note: undo_preview(c, &root),
                        program_missing: !program.exists(),
                        program,
                    }
                })
                .collect(),
            Err(_) => Vec::new(),
        };
    }

    pub(super) fn start_install_beside(
        &mut self,
        id: String,
        profile: BesideProfile,
        context: egui::Context,
    ) {
        if self.task.is_some() {
            return;
        }
        if self.beside_recovery.is_some() {
            self.beside_message = Some(CHECKING_EARLIER.into());
            return;
        }
        let Some(spec) = emulator_download_spec(&id)
            .filter(|s| s.distribution == EmulatorDistribution::GithubAppImage)
        else {
            return;
        };
        if let Err(why) =
            archivefs_core::managed_emulator_install::beside::beside_offer(spec.id, profile)
        {
            self.beside_message = Some(why);
            return;
        }
        let cancellation = EmulatorDownloadCancellation::default();
        let pressed_cancel = cancellation.clone();
        self.cancellation = Some(cancellation.clone());
        let progress_handle = Arc::clone(&self.progress);
        if let Ok(mut current) = progress_handle.lock() {
            *current = None;
        }
        let reporter = EmulatorDownloadProgressReporter::new(move |event| {
            if let Ok(mut current) = progress_handle.lock() {
                *current = Some(event);
            }
        });
        let (sender, receiver) = mpsc::channel();
        self.task = Some((id, receiver));
        self.beside_busy = true;
        self.beside_message = None;
        thread::spawn(move || {
            let result = (|| {
                let root = managed_root()?;
                let transport = HttpsEmulatorDownloadTransport::new();
                let options = EmulatorDownloadOptions {
                    cancellation: Some(cancellation),
                    progress: Some(reporter),
                    ..Default::default()
                };
                let plan = resolve_download_plan(&root, spec, &transport, &options)
                    .map_err(|e| e.to_string())?;
                let manifest = install_beside_with(
                    &root,
                    &plan,
                    &transport,
                    &options,
                    Some(env!("CARGO_PKG_VERSION").to_string()),
                    profile,
                )
                .map_err(|e| {
                    format!("The installation did not finish ({e}). Your own copy was not touched. If a copy had already been put in place, EmuWiz finishes it or removes it the next time you start EmuWiz and open Emulators.")
                })?;
                Ok((
                    manifest.installed_version.clone(),
                    format!(
                        "{} {} is now installed beside your own copy. Your own copy is unchanged and still the one that starts.",
                        spec.display_name, manifest.installed_version
                    ),
                ))
            })();
            let done = match result {
                Ok((version, sentence)) => BesideFinished {
                    undo: false,
                    emulator_id: spec.id.to_string(),
                    version: Some(version),
                    ok: true,
                    sentence,
                    profile_folder: None,
                    choice_change: BesideChoiceChange::Unchanged,
                },
                Err(sentence) => BesideFinished {
                    undo: false,
                    emulator_id: spec.id.to_string(),
                    version: None,
                    ok: false,
                    sentence,
                    profile_folder: None,
                    choice_change: BesideChoiceChange::Unchanged,
                },
            };
            // History before the result is sent; a failure to write it never
            // fails the installation (only a log line).
            if let Ok(root) = managed_root() {
                let told = if done.ok {
                    done.sentence.clone()
                } else if pressed_cancel.is_cancelled()
                    && done.sentence.to_lowercase().contains("cancel")
                {
                    "The installation was cancelled. Nothing of yours was changed.".to_string()
                } else {
                    done.sentence.clone()
                };
                let event = install_event(
                    spec.id,
                    done.version.clone(),
                    done.ok,
                    pressed_cancel.is_cancelled()
                        && done.sentence.to_lowercase().contains("cancel"),
                    told,
                );
                if let Err(error) = record_beside_event(&root, &event) {
                    eprintln!("EmuWiz could not write the version history: {error}");
                }
            }
            let _ = sender.send(TaskResult::Beside(done));
            context.request_repaint();
        });
    }

    pub(super) fn start_undo_beside(
        &mut self,
        id: String,
        install_id: String,
        context: egui::Context,
    ) {
        if self.task.is_some() {
            return;
        }
        if self.beside_recovery.is_some() {
            self.beside_message = Some(CHECKING_EARLIER.into());
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.task = Some((id.clone(), receiver));
        self.beside_busy = true;
        self.beside_message = None;
        thread::spawn(move || {
            // The version of the copy, read before it is removed (for History).
            let undone_version = managed_root().ok().and_then(|root| {
                registered_beside(&root)
                    .into_iter()
                    .find(|j| j.emulator_id == id && j.install_id == install_id)
                    .map(|j| j.version)
            });
            let result = (|| {
                let root = managed_root()?;
                let journal = registered_beside(&root)
                    .into_iter()
                    .find(|j| j.emulator_id == id && j.install_id == install_id)
                    .ok_or("That copy is not in EmuWiz's records any more.".to_string())?;
                let program = beside_program(&root, &journal);
                // The copy Play uses may be undone: Play then goes back to the
                // earlier choice (below). Only unreadable choices refuse.
                let chosen = |_: &std::path::Path| -> Option<String> {
                    archivefs_core::emulator_install_choice::choices_unreadable().map(|_| {
                        "not safe to remove, because your saved emulator choices cannot be read"
                            .to_string()
                    })
                };
                let running = || {
                    !matches!(
                        probe_executable_quiescence(&program),
                        QuiescenceEvidence::Stopped
                    )
                };
                // Read from the choice as it is BEFORE the undo; the undo
                // itself puts the earlier choice back.
                let change = undo_choice_change(&journal, &root);
                undo_beside(&root, &id, &install_id, &chosen, &running).map_err(|e| {
                    // Still a finished copy in the record: it was refused
                    // before anything was touched.
                    let untouched = registered_beside(&root)
                        .iter()
                        .any(|j| j.emulator_id == id && j.install_id == install_id);
                    undo_failed_sentence(untouched, &e.to_string())
                })?;
                // A separate copy's own folder stays (it may hold new saves):
                // the sentence names it, and says a later copy starts empty.
                let kept = (journal.profile == BesideProfile::Separate)
                    .then(|| {
                        archivefs_core::managed_emulator_install::beside::profile_dir(
                            &root,
                            &id,
                            &install_id,
                        )
                    })
                    .filter(|p| p.is_dir());
                let mut said =
                    "The copy beside yours was removed. Your own copy was not touched.".to_string();
                if let Some(folder) = &kept {
                    said.push_str(&format!(
                        " Its own settings and saves were kept in {}. A new copy of this emulator starts with a new, empty folder.",
                        folder.display()
                    ));
                }
                said.push(' ');
                said.push_str(&play_after_undo(&change));
                Ok((said, kept, change))
            })();
            let (ok, sentence, profile_folder, choice_change) = match result {
                Ok((sentence, kept, change)) => (true, sentence, kept, change),
                Err(sentence) => (false, sentence, None, BesideChoiceChange::Unchanged),
            };
            if let Ok(root) = managed_root() {
                let event = undo_event(&id, undone_version, ok, sentence.clone());
                if let Err(error) = record_beside_event(&root, &event) {
                    eprintln!("EmuWiz could not write the version history: {error}");
                }
            }
            let _ = sender.send(TaskResult::Beside(BesideFinished {
                undo: true,
                emulator_id: id.clone(),
                version: None,
                ok,
                sentence,
                profile_folder,
                choice_change,
            }));
            context.request_repaint();
        });
    }

    /// What another page needs to draw the "another version" feature: nothing
    /// is drawn here. Cheap; call it every frame.
    pub(crate) fn dismiss_beside_recovered(&mut self) {
        self.beside_recovery_notes.clear();
    }

    pub(crate) fn beside_view(&self) -> BesideView {
        let progress = self.progress.lock().ok().and_then(|p| p.clone());
        BesideView {
            busy: self.beside_busy,
            message: self.beside_message.clone(),
            received: progress.as_ref().map_or(0, |p| p.bytes_received),
            total: progress.as_ref().and_then(|p| p.total_bytes),
            recovered: self.beside_recovery_notes.clone(),
            copies: self.beside_listed.clone(),
        }
    }

    /// Whether a copy of this kind can be offered for this emulator right
    /// now: `Ok`, or the reason in plain words (the same answer the
    /// installer obeys; also "busy" while another task runs).
    pub(crate) fn beside_offer(
        &self,
        emulator_id: &str,
        profile: BesideProfile,
    ) -> Result<(), String> {
        archivefs_core::managed_emulator_install::beside::beside_offer(emulator_id, profile)?;
        if self.task.is_some() {
            return Err("EmuWiz is busy with another emulator task.".into());
        }
        if self.beside_recovery.is_some() {
            return Err(CHECKING_EARLIER.into());
        }
        Ok(())
    }

    /// Starts the install of the newest official release beside the player's
    /// own copy; progress, the result sentence and the list come from
    /// [`Self::beside_view`] as the worker advances (after [`Self::poll`]).
    pub(crate) fn begin_install_beside(
        &mut self,
        emulator_id: &str,
        profile: BesideProfile,
        context: egui::Context,
    ) {
        self.start_install_beside(emulator_id.to_string(), profile, context);
    }

    /// Removes one copy installed beside (refused when it is chosen, runs or
    /// was changed; the sentence says why).
    pub(crate) fn begin_undo_beside(
        &mut self,
        emulator_id: &str,
        install_id: &str,
        context: egui::Context,
    ) {
        self.start_undo_beside(emulator_id.to_string(), install_id.to_string(), context);
    }

    /// Stops a running install beside (takes effect between downloaded
    /// pieces; a quiet connection ends within about half a minute).
    pub(crate) fn cancel_beside(&self) {
        if let Some(cancellation) = &self.cancellation {
            cancellation.cancel();
        }
    }

    /// Set once an install beside or Undo finished (consumed once), so the
    /// app can record it in History and read the installations again.
    pub(crate) fn take_beside_finished(&mut self) -> Option<BesideFinished> {
        self.beside_finished.take()
    }

    pub(super) fn show_side_by_side(
        &self,
        ui: &mut egui::Ui,
    ) -> Option<EmulatorDownloadPageAction> {
        let mut action = None;
        ui.separator();
        ui.heading("Side-by-side AppImage review");
        ui.label("Review a curated release and an optional local artifact. Review never downloads an AppImage, installs files, runs it, or changes the selected executable.");
        ui.label("To install another version of an emulator, open Emulators and choose it there. Undo of a copy installed beside stays here.");
        if let Some(said) = &self.beside_message {
            ui.label(said);
        }
        if self.beside_busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Working on the copy beside yours…");
                if ui.button("Cancel").clicked() {
                    action = Some(EmulatorDownloadPageAction::Cancel(String::new()));
                }
            });
        }
        for spec in Self::managed_specs() {
            if crate::gui_v2::setup_target::hides(ui.ctx(), spec.id) {
                continue;
            }
            ui.push_id(("side-by-side",spec.id),|ui| {
                ui.group(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(spec.display_name);
                        if ui.add_enabled(self.task.is_none(),egui::Button::new("Review side-by-side")).clicked() {action=Some(EmulatorDownloadPageAction::ReviewSideBySide(spec.id.into(),None));}
                        let clicked=ui.add_enabled(self.task.is_none(),egui::Button::new("Verify local AppImage…")).clicked();
                        if let Some(path)=crate::ui::picker::Dialog::new().of(spec.id).set_title("Choose an already downloaded AppImage for read-only verification").pick_file_if(ui.ctx(),clicked) {action=Some(EmulatorDownloadPageAction::ReviewSideBySide(spec.id.into(),Some(path)));}
                    });
                    if self.task.as_ref().is_some_and(|(id,_)|id==spec.id) && !self.beside_busy {ui.label("Checking…");}
                    for copy in self.beside_copies.iter().filter(|c|c.emulator_id==spec.id) {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(format!("{} {} installed beside yours.", spec.display_name, copy.version));
                            if ui.add_enabled(self.task.is_none(),egui::Button::new("Undo")).on_hover_text("Removes this second copy. Your own copy is not touched.").clicked() {action=Some(EmulatorDownloadPageAction::UndoBeside(spec.id.into(),copy.install_id.clone()));}
                        });
                    }
                    if let Some(result)=self.side_by_side_reviews.get(spec.id) {
                        match result {
                            Err(error)=> {ui.label(format!("Review refused: {error}. Check the curated source or retry metadata retrieval. No artifact was downloaded."));}
                            Ok(review)=>show_review(ui,review),
                        }
                    }
                });
            });
        }
        action
    }
}
fn show_review(ui: &mut egui::Ui, review: &AppImageInstallReview) {
    let plan = &review.plan;
    widgets::status_badge(
        ui,
        if review.refusals.is_empty() {
            "Checked — nothing was changed"
        } else {
            "Refused"
        },
        widgets::StatusTone::Blocked,
    );
    widgets::detail_row(ui, "Proposed release", &plan.release_tag);
    widgets::detail_row(ui, "Publisher catalogue", &plan.project_url);
    widgets::detail_row(ui, "Exact asset", &plan.asset_url);
    widgets::detail_row(
        ui,
        "Published SHA-256",
        plan.expected_sha256.as_deref().unwrap_or("missing"),
    );
    widgets::detail_row(
        ui,
        "Proposed new executable",
        &review
            .proposed_destination
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not planned until source evidence passes".into()),
    );
    if let Some(parent) = &review.staging_parent {
        widgets::detail_row(
            ui,
            "Required adjacent staging parent",
            &parent.display().to_string(),
        );
    }
    if !review.current_installations_inspected {
        ui.label("Current installations were not inspected because source or destination checks failed. Existing installations remain untouched.");
    } else if review.current_installations.is_empty() {
        ui.label("No existing managed-layout installation was observed. External/system installations and profile selections are not adopted; inspect Emulator inventory for those installations.");
    }
    for current in &review.current_installations {
        widgets::detail_row(ui, "Preserved installation", current);
    }
    if let Some(path) = &review.artifact {
        widgets::detail_row(ui, "Local artifact", &path.display().to_string());
    }
    if let Some(digest) = &review.artifact_sha256 {
        widgets::detail_row(ui, "Local bytes verified", digest);
        ui.label("The opened regular file matched the published release digest and x86_64 type 2 AppImage header at review time. This is not a permission to execute or install it.");
    }
    if let Some(free) = review.available_bytes {
        widgets::detail_row(ui, "Destination available bytes", &free.to_string());
    }
    if let Some(required) = review.required_bytes {
        widgets::detail_row(
            ui,
            "Minimum staging/publication bytes",
            &required.to_string(),
        );
    }
    ui.label(COMPATIBILITY);
    for reason in &review.refusals {
        ui.label(format!("Refused: {reason}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_result_does_not_report_installation_or_modify_download_state() {
        let mut page = EmulatorDownloadPageState::default();
        page.entries.insert(
            "pcsx2",
            EmulatorDownloadEntryState::Installed("/kept/pcsx2".into()),
        );
        let before = page.entries.clone();
        page.apply_task_result(
            "pcsx2",
            TaskResult::SideBySide(Box::new(Err("missing upstream digest".into()))),
        );
        assert_eq!(page.entries, before);
        assert_eq!(page.take_completed_install(), None);
        assert_eq!(
            page.side_by_side_reviews.get("pcsx2"),
            Some(&Err("missing upstream digest".into()))
        );
    }
    #[test]
    fn blue_presents_all_curated_review_lanes_without_expanding_bootstrap_policy() {
        assert_eq!(
            EmulatorDownloadPageState::managed_specs()
                .map(|s| s.id)
                .collect::<Vec<_>>(),
            vec![
                "pcsx2",
                "ppsspp",
                "rpcs3",
                "duckstation",
                "xemu",
                "amiberry",
                // Added with the Update Centre: curated review lanes only.
                // The bootstrap policy below is unchanged.
                "flycast",
                "cemu",
                "rmg",
                "snes9x",
                "mgba"
            ]
        );
        assert_eq!(
            EmulatorDownloadPageState::managed_bootstrap_specs()
                .map(|s| s.id)
                .collect::<Vec<_>>(),
            vec!["pcsx2", "ppsspp"]
        );
    }
}

#[cfg(test)]
mod recovery_worker_tests {
    use super::*;

    #[test]
    fn nothing_starts_while_an_interrupted_install_is_still_being_checked() {
        let context = egui::Context::default();
        let (sender, receiver) = mpsc::channel();
        let mut page = EmulatorDownloadPageState {
            beside_recovery: Some(receiver),
            ..Default::default()
        };
        page.begin_undo_beside("ppsspp", "install-1", context.clone());
        assert!(page.task.is_none(), "no Undo beside the clean-up");
        assert_eq!(page.beside_message.as_deref(), Some(CHECKING_EARLIER));
        page.begin_install_beside("ppsspp", BesideProfile::Separate, context.clone());
        assert!(page.task.is_none(), "no installation beside the clean-up");
        page.poll_beside_recovery(&context);
        assert!(page.beside_recovery.is_some(), "still running");

        sender
            .send(vec![(
                "ppsspp".into(),
                "install-1".into(),
                BesideRecovery::RolledBack,
            )])
            .unwrap();
        page.poll_beside_recovery(&context);
        assert!(page.beside_recovery.is_none());
        let notes = page.beside_view().recovered;
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].outcome, BesideRecoveryKind::InstallRemoved);
        assert_eq!(page.beside_message, None, "the waiting sentence is over");
    }

    #[test]
    fn a_refused_undo_never_sounds_half_done() {
        let refused = undo_failed_sentence(true, "this emulator is running; close it first");
        assert!(refused.starts_with("Nothing was removed"), "{refused}");
        let stopped = undo_failed_sentence(false, "the disk is full");
        assert!(stopped.contains("did not finish"), "{stopped}");
        assert!(!stopped.contains("Nothing was removed"), "{stopped}");
    }

    #[test]
    fn a_clean_up_that_dies_says_so_and_does_not_block_for_ever() {
        let context = egui::Context::default();
        let (sender, receiver) = mpsc::channel();
        drop(sender);
        let mut page = EmulatorDownloadPageState {
            beside_recovery: Some(receiver),
            ..Default::default()
        };
        page.poll_beside_recovery(&context);
        assert!(page.beside_recovery.is_none());
        assert!(page.beside_message.unwrap().contains("could not finish"));
    }
}
