//! The "Identify unknown games" page: inventory counts, the opt-in batch and
//! its results. Drawing never changes anything; the only action is the
//! person's own Look up click, and results are proposals only.
use super::super::App;
use super::super::routes::Route;
use super::{BATCH_SIZES, Kind, Outcome, Row, Scope, batch, counts, inventory, tally};
use eframe::egui;
use std::sync::Arc;

pub(super) const READ_ONLY: &str = "Read-only. Results are proposals only: nothing here changes your Library, database, files or launch settings, and nothing is downloaded. Nothing is saved; results last until EmuWiz closes.";
pub(super) const PRIVACY: &str = "Hasheous (hasheous.org) is an online service. EmuWiz reads each game's file on this computer to work out its SHA-1 (or uses a SHA-1 it saved), then sends only SHA-1 values: never a file name, path or file content. Requests go one at a time, at most one a second; a repeated SHA-1 is answered from this session's memory; if Hasheous asks EmuWiz to slow down or does not answer, the batch stops and nothing more is sent.";
pub(super) const NOT_VERIFICATION: &str = "A match means Hasheous lists that SHA-1 in another project's catalogue. It is not checked against your catalogues and does not verify the game. A match found only by the NES ROM data (without its header) is labelled as such.";
pub(super) const CONSENT: &str = "I understand: send SHA-1 values of these games to Hasheous";

/// The inventory for one loaded Library, worked out once per load.
#[derive(Default)]
pub(in crate::gui_v2) struct InventoryCache {
    library: usize,
    /// What the inventory reads from each game, so an in-place edit (which
    /// keeps the allocation) still rebuilds the rows.
    stamp: u64,
    rows: Arc<Vec<Row>>,
}

/// A cheap summary of what the inventory reads from the Library's games.
pub(super) fn library_stamp(games: &[crate::gui_v2::library::Game]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for game in games {
        game.archive.id.hash(&mut hasher);
        game.platform.hash(&mut hasher);
        game.saved_hashes.is_some().hash(&mut hasher);
        game.dat_proof_invalidated.hash(&mut hasher);
        game.dat_exact.is_some().hash(&mut hasher);
        game.screenscraper.is_some().hash(&mut hasher);
        game.attention.hash(&mut hasher);
        (game.dat_state == Some(archivefs_core::LibraryDatState::NoMatch)).hash(&mut hasher);
    }
    hasher.finish()
}

impl App {
    pub(in crate::gui_v2) fn unknown_games_page(&mut self, ui: &mut egui::Ui) {
        let state = &mut self.tools.unknown_games;
        state.poll();
        if state.running() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        // Which games are verified is not known yet (or could not be read):
        // nothing is offered for a lookup until it is.
        if !self.library.settled() || self.library.results_failed() {
            ui.label(if self.library.results_failed() {
                super::super::library::LOOKUP_AFTER_FAILED_CHECKS
            } else {
                super::super::library::LOOKUP_AFTER_CHECKS
            });
            return;
        }
        let key = Arc::as_ptr(&self.library) as usize;
        let stamp = library_stamp(&self.library.games);
        if self.tools.unknown_games_inventory.library != key
            || self.tools.unknown_games_inventory.stamp != stamp
        {
            self.tools.unknown_games_inventory = InventoryCache {
                library: key,
                stamp,
                rows: Arc::new(inventory(&self.library.games)),
            };
        }
        let all_rows = Arc::clone(&self.tools.unknown_games_inventory.rows);
        let state = &mut self.tools.unknown_games;
        // Games a finished batch already settled give way to the next ones.
        let rows = state.unsettled(&all_rows);
        ui.label("Games EmuWiz cannot yet name, and an optional Hasheous lookup that suggests what they are.");
        ui.small(READ_ONLY);
        ui.add_space(6.0);
        let counted = counts(&all_rows);
        ui.strong(format!("Inventory: {} games", all_rows.len()));
        for kind in Kind::ALL {
            ui.label(format!(
                "· {}: {}",
                kind.label(),
                counted.get(&kind).copied().unwrap_or(0)
            ));
        }
        let unidentified = batch(&rows, Scope::Unidentified, usize::MAX).len();
        let unverified = batch(&rows, Scope::Unverified, usize::MAX).len();
        ui.add_space(6.0);
        ui.add_enabled_ui(!state.running(), |ui| {
            ui.radio_value(
                &mut state.scope,
                Scope::Unidentified,
                format!("Unidentified games first: {unidentified} can be looked up (unknown title or system, conflicting system)"),
            );
            ui.radio_value(
                &mut state.scope,
                Scope::Unverified,
                format!("Optional, separate: {unverified} games with a known title and system whose identity is not verified"),
            );
        });
        ui.add_enabled_ui(!state.running(), |ui| {
            ui.horizontal(|ui| {
                ui.label("Games per batch:");
                egui::ComboBox::from_id_salt("unknown-games-batch-size")
                    .selected_text(state.batch_size.to_string())
                    .show_ui(ui, |ui| {
                        for size in BATCH_SIZES {
                            ui.selectable_value(&mut state.batch_size, size, size.to_string());
                        }
                    });
            });
        });
        let planned = batch(&rows, state.scope, state.batch_size);
        ui.small(format!(
            "One batch takes up to {}, spread across systems, at one request per second. Run it again for the next batch.",
            state.batch_size
        ));
        match crate::selected_evidence_page::hasheous_key() {
            crate::selected_evidence_page::KeyState::None => {
                ui.small("No Hasheous key file: lookups are anonymous. To use your own key, put it in a file named hasheous-key in the EmuWiz settings folder (owner-only).");
            }
            crate::selected_evidence_page::KeyState::Loaded(_) => {
                ui.small("Using your Hasheous key file. The key is never shown or logged.");
            }
            crate::selected_evidence_page::KeyState::Unusable(why) => {
                ui.colored_label(
                    egui::Color32::from_rgb(200, 120, 0),
                    format!("Your Hasheous key file can't be used: {why}. Nothing will be sent until that is fixed."),
                );
            }
        }
        if !planned.is_empty() {
            egui::CollapsingHeader::new(format!(
                "Games that will be looked up ({})",
                planned.len()
            ))
            .id_salt("unknown-games-preview")
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(180.0)
                    .min_scrolled_height(180.0)
                    .show(ui, |ui| {
                        for row in &planned {
                            ui.small(format!("{} ({})", row.title, row.platform));
                        }
                    });
            });
        }
        ui.small(PRIVACY);
        ui.small(NOT_VERIFICATION);
        let mut start = false;
        let mut cancel = false;
        ui.add_enabled_ui(!state.running(), |ui| {
            ui.checkbox(&mut state.consent, CONSENT);
        });
        ui.horizontal(|ui| {
            if state.running() {
                ui.spinner();
                if let Some(run) = &state.run {
                    ui.label(format!("Looked up {} of {}…", run.results.len(), run.total));
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            } else if ui
                .add_enabled(
                    state.consent && !planned.is_empty() && state.waiting_secs().is_none(),
                    egui::Button::new(format!("Look up {} on Hasheous", planned.len())),
                )
                .clicked()
            {
                start = true;
            }
            if let Some(seconds) = state.waiting_secs() {
                ui.label(format!(
                    "Hasheous asked EmuWiz to wait. You can look up again in about {seconds} seconds."
                ));
            }
        });
        if start {
            state.start(planned, Some(ui.ctx().clone()));
        }
        if cancel {
            state.cancel();
        }
        let mut open = None;
        if let Some(run) = &state.run {
            ui.separator();
            if let Some(totals) = &run.totals {
                ui.label(format!(
                    "Finished: {} requests sent, {} answered from memory.",
                    totals.requests, totals.cache_hits
                ));
                if let Some(why) = &totals.stopped {
                    ui.label(format!("Stopped sending after {why}."));
                }
            }
            let systems = tally(&run.results);
            egui::CollapsingHeader::new("By system")
                .default_open(true)
                .show(ui, |ui| {
                    for (system, t) in &systems {
                        ui.label(format!(
                            "{system}: {} looked up · {} matched, system agrees · {} matched, system not compared · {} system disagrees · {} unmatched{} · {} ambiguous · {} skipped · {} failed{}",
                            t.looked_up,
                            t.matched,
                            t.matched_not_compared,
                            t.system_disagrees,
                            t.unmatched,
                            t.unmatched_percent()
                                .map(|p| format!(" ({p}%)"))
                                .unwrap_or_default(),
                            t.ambiguous,
                            t.skipped,
                            t.failed,
                            if t.payload_lookups > 0 {
                                format!(
                                    " · NES ROM-data lookups {}, matches found only that way {}",
                                    t.payload_lookups, t.recovered_by_payload
                                )
                            } else {
                                String::new()
                            }
                        ));
                    }
                });
            for label in [
                "Matched",
                "System disagrees",
                "Ambiguous",
                "Unmatched",
                "Skipped",
                "Failed",
            ] {
                let group: Vec<_> = run
                    .results
                    .iter()
                    .filter(|r| r.outcome.label() == label)
                    .collect();
                if group.is_empty() {
                    continue;
                }
                egui::CollapsingHeader::new(format!("{label} ({})", group.len()))
                    .id_salt(("unknown-games", label))
                    .show(ui, |ui| {
                        for result in group {
                            ui.group(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.strong(&result.title);
                                    ui.small(format!(
                                        "Library: {} · {}",
                                        result.platform,
                                        result.kind.label()
                                    ));
                                    if ui.small_button("Game Details").clicked() {
                                        open = Some(result.archive_id);
                                    }
                                });
                                if let Some(proposal) = &result.proposal {
                                    ui.label(format!(
                                        "Hasheous suggestion: {}{} — from {}",
                                        proposal.title,
                                        proposal
                                            .platform
                                            .as_deref()
                                            .map(|p| format!(" ({p})"))
                                            .unwrap_or_default(),
                                        proposal.sources.join(", ")
                                    ));
                                }
                                if let Some(system) = &result.system {
                                    ui.label(system.label());
                                    if matches!(system, super::SystemCheck::Disagrees { .. })
                                        && let Some(source) = &result.platform_source
                                    {
                                        ui.small(format!(
                                            "The Library's system was recorded from: {source}"
                                        ));
                                    }
                                }
                                for candidate in &result.candidates {
                                    ui.small(format!("· {}", super::attribution(candidate)));
                                }
                                match &result.outcome {
                                    Outcome::Skipped(why) | Outcome::Failed(why) => {
                                        ui.small(why);
                                    }
                                    _ => {}
                                }
                                for answer in &result.answers {
                                    ui.small(format!(
                                        "Sent {} {}{}: {}",
                                        answer.basis.label(),
                                        answer.sha1,
                                        if answer.cached { " (from memory)" } else { "" },
                                        super::super::hasheous_check::status_line(&answer.outcome)
                                    ));
                                }
                                if let Some(note) = &result.nes_note {
                                    ui.small(note);
                                }
                            });
                        }
                    });
            }
        }
        if let Some(id) = open {
            self.go(Route::Game(id));
        }
    }
}
