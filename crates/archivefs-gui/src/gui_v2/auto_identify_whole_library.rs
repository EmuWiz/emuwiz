//! "Identify the whole library": the person asks once for every game that can
//! be checked.
//!
//! It is the ordinary background identification with network storage included,
//! because the person asked: the same worker, the same plan and the same
//! order, a library backup before the first save, and the same giving way to a
//! game, a stream and other library work. It runs whether or not automatic
//! identification is on, ends by itself when nothing is left to read, and goes
//! on after a restart ([`super::super::backend::Preferences`] keeps that it was
//! asked for). Results that still hold are never read again.
use super::super::cleanup_duplicates_ui::size_words;
use super::*;
use crate::ui::page_kit;

pub(in crate::gui_v2) const WHOLE_LIBRARY: &str = "Identify the whole library";

/// What the check of the whole library has done since it was asked for, or
/// since EmuWiz was opened.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::gui_v2) struct WholeLibrary {
    verified: usize,
    no_match: usize,
    need_choice: usize,
    no_answer: usize,
    /// (done, of) for each system with something to read.
    systems: BTreeMap<String, (usize, usize)>,
    /// The pass under way belongs to it: one that began before does not.
    in_pass: bool,
    /// Network storage is part of it: the person left it ticked.
    pub network: bool,
}

impl WholeLibrary {
    fn examined(&self) -> usize {
        self.verified + self.no_match + self.need_choice + self.no_answer
    }

    fn done_of(&self) -> (usize, usize) {
        self.systems
            .values()
            .fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1))
    }

    fn results(&self) -> String {
        let mut words = format!(
            "{} verified, {} in no installed catalogue, {} need a choice",
            count(self.verified),
            count(self.no_match),
            count(self.need_choice)
        );
        if self.no_answer > 0 {
            words.push_str(&format!(
                ", {} could not be compared (each game says why)",
                count(self.no_answer)
            ));
        }
        words
    }

    /// A line for each system, those with games left first.
    fn system_lines(&self) -> Vec<String> {
        let mut systems: Vec<_> = self.systems.iter().collect();
        systems.sort_by_key(|(_, (done, of))| std::cmp::Reverse(of.saturating_sub(*done)));
        systems
            .into_iter()
            .map(|(system, (done, of))| {
                format!(
                    "{}: {} of {}",
                    archivefs_core::platform::display_name_for(system),
                    count(*done),
                    count(*of)
                )
            })
            .collect()
    }
}

/// The games the button would read and those it would leave out, from the one
/// count of the collection. Arcade sets have their own check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::gui_v2) struct ToIdentify {
    pub first: usize,
    pub again: usize,
    pub network: usize,
    pub no_catalogue: usize,
    pub away: usize,
    /// The recorded file sizes of the first two, and of `network`.
    pub local_bytes: u64,
    pub network_bytes: u64,
}

impl ToIdentify {
    fn local(&self) -> usize {
        self.first + self.again
    }

    /// The games a press reads, with or without network storage.
    pub fn games(&self, with_network: bool) -> usize {
        self.local() + if with_network { self.network } else { 0 }
    }

    /// What is read from this computer's own drives, and how much that is.
    fn local_words(&self) -> String {
        let mut read = Vec::new();
        for (games, what) in [
            (self.first, "never checked"),
            (self.again, "checked before, to be checked again"),
        ] {
            if games > 0 {
                read.push(format!("{} {what}", count(games)));
            }
        }
        format!(
            "On this computer's drives: {}. Their files are {} together; games whose checksum is already known need little reading.",
            read.join(", "),
            size_words(self.local_bytes)
        )
    }

    /// The choice to read network storage too, with its amount.
    fn network_words(&self) -> String {
        format!(
            "Also read {} on network storage: {} over the network",
            games_words(self.network),
            size_words(self.network_bytes)
        )
    }

    /// What no press reads, and why. Empty when there is nothing.
    fn left_out_words(&self) -> String {
        let mut left = Vec::new();
        for (games, why) in [
            (self.no_catalogue, "without a suitable catalogue"),
            (self.away, "on storage that cannot be reached now"),
        ] {
            if games > 0 {
                left.push(format!("{} {why}", count(games)));
            }
        }
        match left.is_empty() {
            true => String::new(),
            false => format!("Left out: {}.", left.join(", ")),
        }
    }
}

impl State {
    /// The person's press. A pass under way ends first: its plan leaves the
    /// games on network storage out.
    pub(in crate::gui_v2) fn check_whole_library(&mut self, now: Instant, network: bool) {
        if self.whole.is_some() {
            return;
        }
        self.whole = Some(WholeLibrary {
            network,
            ..Default::default()
        });
        self.whole_result = None;
        self.whole_changed = true;
        self.stopped_for_session = false;
        self.count_once = false;
        self.up_to_date = false;
        self.idle_key = None;
        self.forget_plans();
        if self.busy() && self.system_now.is_none() {
            self.request_stop();
        }
        self.ask(now);
    }

    /// The person's Stop: what was saved stays, and nothing of it goes on.
    pub(in crate::gui_v2) fn stop_whole_library(&mut self) {
        let Some(whole) = self.whole.take() else {
            return;
        };
        self.whole_changed = true;
        self.whole_result = Some(match whole.examined() {
            0 => "Stopped. Nothing was checked.".into(),
            games => format!(
                "Stopped. Checked {}: {}. They keep their result.",
                games_words(games),
                whole.results()
            ),
        });
        self.forget_plans();
        if self.busy() && self.system_now.is_none() {
            self.person_stop.store(true, Ordering::Relaxed);
            self.request_stop();
        }
    }

    /// It was asked for before EmuWiz was closed and had not ended.
    pub(in crate::gui_v2) fn go_on_with_whole_library(&mut self, asked: bool, network: bool) {
        self.whole = asked.then(|| WholeLibrary {
            network,
            ..Default::default()
        });
    }

    /// Whether it began, ended or was stopped since this was last asked: that
    /// is kept with the settings.
    pub(in crate::gui_v2) fn take_whole_changed(&mut self) -> bool {
        std::mem::take(&mut self.whole_changed)
    }

    /// Whether passes follow each other without a person: the standing setting
    /// or a whole-library check that has not ended.
    pub(in crate::gui_v2) fn runs_by_itself(&self) -> bool {
        self.enabled || self.whole.is_some()
    }

    /// Whether a pass over all systems reads network storage.
    pub(in crate::gui_v2) fn reads_remote(&self) -> bool {
        self.include_remote || self.whole.as_ref().is_some_and(|whole| whole.network)
    }

    pub(super) fn whole_pass_begins(&mut self) {
        let ours = self.system_now.is_none();
        if let Some(whole) = &mut self.whole {
            whole.in_pass = ours;
        }
    }

    /// The check of the whole library, while the pass under way is part of it.
    fn whole_in_pass(&mut self) -> Option<&mut WholeLibrary> {
        self.whole.as_mut().filter(|whole| whole.in_pass)
    }

    /// What a pass still has to read, by system.
    pub(super) fn whole_planned(&mut self, left: Vec<(String, usize)>) {
        if let Some(whole) = self.whole_in_pass() {
            for (done, of) in whole.systems.values_mut() {
                *of = *done;
            }
            for (system, games) in left {
                whole.systems.entry(system).or_default().1 += games;
            }
        }
    }

    pub(super) fn whole_saved(
        &mut self,
        verified: usize,
        no_match: usize,
        need_choice: usize,
        no_answer: usize,
    ) {
        let at = self.running.as_ref().and_then(|running| running.at.clone());
        if let Some(whole) = self.whole_in_pass() {
            whole.verified += verified;
            whole.no_match += no_match;
            whole.need_choice += need_choice;
            whole.no_answer += no_answer;
            if let Some((done, _)) = at.and_then(|system| whole.systems.get_mut(&system)) {
                *done += verified + no_match + need_choice + no_answer;
            }
        }
    }

    /// A pass of it found nothing more to read: it has ended.
    pub(super) fn whole_library_ends(&mut self, retry_later: usize) {
        if self.whole_in_pass().is_none() {
            return;
        }
        let Some(whole) = self.whole.take() else {
            return;
        };
        self.whole_changed = true;
        let mut words = match whole.examined() {
            0 => "Done. No game had to be read: every result still holds.".to_string(),
            games => format!(
                "Done. Checked {}: {}. Results that still held were kept and not read again.",
                games_words(games),
                whole.results()
            ),
        };
        if retry_later > 0 {
            words.push_str(&format!(
                " {} could not be read at the last try and {} tried again later.",
                games_words(retry_later),
                if retry_later == 1 { "is" } else { "are" }
            ));
        }
        self.whole_result = Some(words);
    }

    /// Progress over everything, and why it does not read right now.
    pub(in crate::gui_v2) fn whole_library_words(&self) -> Option<String> {
        let whole = self.whole.as_ref()?;
        let (done, of) = whole.done_of();
        let mut words = if of > 0 {
            format!("{} of {}", count(done), games_words(of))
        } else {
            "Finding out which games to read".to_string()
        };
        if whole.examined() > 0 {
            words.push_str(&format!(": {}", whole.results()));
        }
        words.push('.');
        if self.running.is_none() || self.pausing() {
            words.push(' ');
            words.push_str(&self.status_line());
        } else if let Some(system) = self
            .running
            .as_ref()
            .and_then(|running| running.at.as_ref())
        {
            words.push_str(&format!(
                " Reading {} now.",
                archivefs_core::platform::display_name_for(system)
            ));
        }
        Some(words)
    }

    /// The one button for the whole library, its progress and its result.
    pub(in crate::gui_v2) fn show_whole_library(
        &mut self,
        ui: &mut egui::Ui,
        now: Instant,
        left: Option<ToIdentify>,
    ) {
        let words = self.whole_library_words();
        let games = left.map_or(0, |left| left.games(true));
        if words.is_none() && games == 0 && self.whole_result.is_none() {
            return;
        }
        page_kit::card_frame(ui, |ui| {
            if let (Some(words), Some(whole)) = (words, &self.whole) {
                ui.strong("Identifying the whole library");
                let (done, of) = whole.done_of();
                if of > 0 {
                    ui.add(egui::ProgressBar::new(done as f32 / of as f32).desired_width(360.0));
                }
                ui.label(words);
                let lines = whole.system_lines();
                if !lines.is_empty() {
                    ui.collapsing("By system", |ui| {
                        for line in &lines {
                            ui.weak(line);
                        }
                    });
                }
                ui.weak(
                    "Goes on by itself after a pause, a game or a restart. Your files are only read.",
                );
                ui.horizontal(|ui| {
                    if self.stopped_for_session {
                        if page_kit::secondary_button(ui, "Resume").clicked() {
                            self.resume(now);
                        }
                    } else if page_kit::secondary_button(ui, "Pause").clicked() {
                        self.stop_for_session();
                    }
                    if page_kit::secondary_button(ui, "Stop")
                        .on_hover_text("Ends it. Games already checked keep their result.")
                        .clicked()
                    {
                        self.stop_whole_library();
                    }
                });
                return;
            }
            if let Some(result) = &self.whole_result {
                ui.label(result);
            }
            let Some(left) = left.filter(|_| games > 0) else {
                return;
            };
            // What a press reads and how much, before it is pressed.
            if left.local() > 0 {
                ui.label(left.local_words());
            }
            let asks = left.network > 0 && !self.include_remote;
            if asks {
                ui.checkbox(&mut self.whole_with_network, left.network_words());
            } else if left.network > 0 {
                ui.label(format!("{}.", left.network_words()));
            }
            let network = left.network > 0 && (self.whole_with_network || !asks);
            let games = left.games(network);
            let label = format!("{WHOLE_LIBRARY} ({})", games_words(games));
            ui.add_enabled_ui(games > 0, |ui| {
                if page_kit::primary_button(ui, &label)
                    .on_hover_text(
                        "Runs at low priority, one drive at a time, and waits while you play or stream. Results that still hold are not read again.",
                    )
                    .clicked()
                {
                    self.check_whole_library(now, network);
                }
            });
            let out = left.left_out_words();
            if !out.is_empty() {
                ui.weak(out);
            }
        });
        ui.add_space(8.0);
    }
}

fn games_words(games: usize) -> String {
    format!(
        "{} {}",
        count(games),
        if games == 1 { "game" } else { "games" }
    )
}

#[cfg(test)]
#[path = "auto_identify_whole_library_tests.rs"]
mod tests;
