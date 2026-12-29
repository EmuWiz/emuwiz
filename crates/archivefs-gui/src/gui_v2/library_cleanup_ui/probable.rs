//! "Review probable matches": old records that may be a game listed somewhere
//! else now. A person looks and picks; nothing is ticked beforehand, nothing
//! here is part of Clean Up Everything, and every row says that the contents
//! were never compared.

use super::{Msg, Stage, State, backend, database_path, gate, start};
use archivefs_core::library_cleanup::{CleanupSummary, ProbableMatch};
use eframe::egui;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

pub(super) const OPEN: &str = "Review probable matches\u{2026}";
const GROUPS_SHOWN: usize = 20;
const GAMES_SHOWN: usize = 100;

/// Old records exist that no proof covers.
pub(super) fn offered(summary: &CleanupSummary) -> bool {
    let r = &summary.relocated;
    r.probable + r.ambiguous + r.name_size_only > 0 || !summary.removed_folders.is_empty()
}

pub(super) fn open(state: &mut State, ctx: &egui::Context) {
    state.stage = Stage::Previewing;
    start(state, ctx, |_cancel, say| {
        let result = (|| {
            let db = archivefs_core::Database::open_read_only(database_path()?)
                .map_err(|e| e.to_string())?;
            backend::probable_matches(&db, &gate()).map_err(|e| e.to_string())
        })();
        say(Msg::Probable(result));
    });
}

/// What the person picked, and the folders they said the files are gone from.
pub(super) struct Picked {
    matches: Vec<ProbableMatch>,
    said_gone: Vec<PathBuf>,
}

pub(super) fn combine(state: &mut State, ctx: &egui::Context, picked: Picked) {
    state.stage = Stage::Applying;
    state.progress = None;
    start(state, ctx, move |cancel, say| {
        let result = (|| {
            let mut db = archivefs_core::Database::open_existing(database_path()?)
                .map_err(|e| e.to_string())?;
            backend::combine_chosen(
                &mut db,
                &picked.matches,
                &picked.said_gone,
                &mut |p| say(Msg::Progress(p)),
                &cancel,
            )
            .map_err(|e| e.to_string())
        })();
        say(Msg::Applied(result));
    });
}

/// The folders and the recorded systems, before and now.
type GroupKey = (PathBuf, PathBuf, Option<String>, Option<String>);

/// The games of one system folder that may be in one other now, all with the
/// same recorded systems: one choice for the person.
struct Group {
    from: PathBuf,
    to: PathBuf,
    games: Vec<usize>,
    /// Set when the recorded systems differ.
    systems: Option<String>,
}

pub(super) struct Review {
    matches: Vec<ProbableMatch>,
    groups: Vec<Group>,
    ticked: HashSet<usize>,
    /// Removed folders whose drive EmuWiz never recorded, and whether the
    /// person said that the files are gone from it.
    unknown_drives: BTreeMap<PathBuf, bool>,
    filter: String,
    page: usize,
    /// The question before anything changes is showing.
    asking: bool,
}

fn systems_differ(found: &ProbableMatch) -> bool {
    found.old_system.is_none() || found.old_system != found.new_system
}

fn system(name: Option<&String>) -> &str {
    name.map_or("no system", String::as_str)
}

/// Both systems, when they differ.
fn systems_words(found: &ProbableMatch) -> Option<String> {
    systems_differ(found).then(|| {
        format!(
            "Listed as {} before and as {} now",
            system(found.old_system.as_ref()),
            system(found.new_system.as_ref())
        )
    })
}

/// What is known of one game, in words.
fn row_words(found: &ProbableMatch) -> String {
    let from = match &found.removed_folder {
        Some(folder) => format!(
            "from the removed folder {}, not found there now: ",
            folder.display()
        ),
        None => "not found there now: ".to_owned(),
    };
    let date = if found.same_date {
        "same name, size and date"
    } else {
        "same name and size"
    };
    let systems = systems_words(found).map_or_else(String::new, |words| format!(". {words}"));
    format!("{from}{date}, contents never compared{systems}")
}

impl Review {
    pub(super) fn new(matches: Vec<ProbableMatch>) -> Self {
        let mut by_folder: BTreeMap<GroupKey, Vec<usize>> = BTreeMap::new();
        for (index, found) in matches.iter().enumerate() {
            by_folder
                .entry((
                    found.old_folder.clone(),
                    found.new_folder.clone(),
                    found.old_system.clone(),
                    found.new_system.clone(),
                ))
                .or_default()
                .push(index);
        }
        let mut groups: Vec<Group> = by_folder
            .into_iter()
            .map(|((from, to, _, _), games)| Group {
                systems: systems_words(&matches[games[0]]),
                from,
                to,
                games,
            })
            .collect();
        groups.sort_by_key(|group| std::cmp::Reverse(group.games.len()));
        let unknown_drives = matches
            .iter()
            .filter(|found| found.storage_unknown)
            .filter_map(|found| found.removed_folder.clone())
            .map(|folder| (folder, false))
            .collect();
        Self {
            matches,
            groups,
            unknown_drives,
            ticked: HashSet::new(),
            filter: String::new(),
            page: 0,
            asking: false,
        }
    }

    pub(super) fn body(&mut self, ui: &mut egui::Ui) {
        if self.matches.is_empty() {
            ui.strong("There are no probable matches to review.");
            ui.label(
                "An old record is listed here only when exactly one game listed now has the same \
                 file name and size, and the old file is really gone.",
            );
            return;
        }
        if self.asking {
            self.question(ui);
            return;
        }
        ui.strong(format!(
            "{} old records may be games you still have somewhere else",
            self.matches.len()
        ));
        ui.label(
            "The file name and size are the same. The contents were never compared, and EmuWiz \
             has no stored checksum that could prove it. You need not go through them: they do \
             no harm and stay as they are. Tick a group only if you know that you moved it.",
        );
        ui.label(
            "Artwork was not checked. EmuWiz does not know whether these old records have \
             pictures of their own that the game listed now lacks.",
        );
        for (folder, said_gone) in &mut self.unknown_drives {
            ui.add_space(6.0);
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "EmuWiz never recorded which drive {} was on. It cannot tell whether these \
                     files are gone or their drive is not connected.",
                    folder.display()
                ),
            );
            let of_it = |found: &&ProbableMatch| found.removed_folder.as_ref() == Some(folder);
            let words = format!(
                "I know that the drive of {} is connected and that the files of these {} records \
                 are gone from it",
                folder.display(),
                self.matches.iter().filter(of_it).count()
            );
            if ui.checkbox(said_gone, words).changed() && !*said_gone {
                let matches = &self.matches;
                self.ticked
                    .retain(|index| matches[*index].removed_folder.as_ref() != Some(folder));
            }
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("Find");
            if ui.text_edit_singleline(&mut self.filter).changed() {
                self.page = 0;
            }
        });
        let wanted = self.filter.trim().to_lowercase();
        let shown: Vec<usize> = (0..self.groups.len())
            .filter(|index| {
                let group = &self.groups[*index];
                let has = |path: &PathBuf| path.to_string_lossy().to_lowercase().contains(&wanted);
                wanted.is_empty()
                    || has(&group.from)
                    || has(&group.to)
                    || group.games.iter().any(|i| has(&self.matches[*i].old_path))
            })
            .collect();
        let pages = shown.len().div_ceil(GROUPS_SHOWN).max(1);
        self.page = self.page.min(pages - 1);
        for index in shown
            .iter()
            .skip(self.page * GROUPS_SHOWN)
            .take(GROUPS_SHOWN)
        {
            self.group(ui, *index);
        }
        if shown.is_empty() {
            ui.label("Nothing here has that in its name or folder.");
        }
        if pages > 1 {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(self.page > 0, egui::Button::new("Previous"))
                    .clicked()
                {
                    self.page -= 1;
                }
                ui.label(format!("Page {} of {pages}", self.page + 1));
                let more = self.page + 1 < pages;
                if ui.add_enabled(more, egui::Button::new("Next")).clicked() {
                    self.page += 1;
                }
            });
        }
    }

    fn group(&mut self, ui: &mut egui::Ui, index: usize) {
        let group = &self.groups[index];
        let chosen = group
            .games
            .iter()
            .filter(|i| self.ticked.contains(*i))
            .count();
        ui.separator();
        let mut all = chosen == group.games.len();
        let words = format!("{} games ({chosen} ticked)", group.games.len());
        // Every game of a group lies in one folder, so in one removed folder.
        let answered = self.answered(group);
        let tick = egui::Checkbox::new(&mut all, words)
            .indeterminate(chosen > 0 && chosen < group.games.len());
        if ui.add_enabled(answered, tick).changed() {
            for game in &group.games {
                if all {
                    self.ticked.insert(*game);
                } else {
                    self.ticked.remove(game);
                }
            }
        }
        ui.label(format!("Before: {}", group.from.display()));
        ui.label(format!("Now: {}", group.to.display()));
        if let Some(systems) = &group.systems {
            ui.colored_label(ui.visuals().warn_fg_color, systems);
        }
        egui::CollapsingHeader::new("Show the games")
            .id_salt(("probable-games", index))
            .show(ui, |ui| {
                for game in group.games.iter().take(GAMES_SHOWN) {
                    let found = &self.matches[*game];
                    let name = found.old_path.file_name().unwrap_or_default();
                    let mut on = self.ticked.contains(game);
                    let tick = egui::Checkbox::new(&mut on, name.to_string_lossy());
                    if ui.add_enabled(answered, tick).changed() {
                        if on {
                            self.ticked.insert(*game);
                        } else {
                            self.ticked.remove(game);
                        }
                    }
                    ui.weak(row_words(found));
                }
                let hidden = group.games.len().saturating_sub(GAMES_SHOWN);
                if hidden > 0 {
                    ui.label(format!(
                        "{hidden} more are not shown here. The tick above covers them too."
                    ));
                }
            });
    }

    /// Whether the group may be ticked: its drive is known, or the person
    /// answered for it.
    fn answered(&self, group: &Group) -> bool {
        group.games.iter().all(|index| {
            let found = &self.matches[*index];
            !found.storage_unknown
                || found
                    .removed_folder
                    .as_ref()
                    .is_some_and(|folder| self.unknown_drives.get(folder) == Some(&true))
        })
    }

    fn question(&self, ui: &mut egui::Ui) {
        let differ = self
            .ticked
            .iter()
            .filter(|index| systems_differ(&self.matches[**index]))
            .count();
        ui.strong(format!(
            "Combine {} old records with the games listed now?",
            self.ticked.len()
        ));
        ui.label(super::NEVER);
        ui.label(
            "Checks, details and collections of an old record go to the game listed now where it \
             has none of its own. The contents of the files were never compared.",
        );
        if differ > 0 {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("{differ} of them were listed under another system before."),
            );
        }
    }

    /// The picked records, once the person confirmed them.
    pub(super) fn actions(&mut self, ui: &mut egui::Ui) -> Option<Picked> {
        if self.asking {
            if ui.button("Back to the list").clicked() {
                self.asking = false;
            }
            let go = ui.button(format!("Combine {} records", self.ticked.len()));
            return go.clicked().then(|| {
                let mut chosen: Vec<usize> = self.ticked.iter().copied().collect();
                chosen.sort_unstable();
                Picked {
                    matches: chosen
                        .into_iter()
                        .map(|i| self.matches[i].clone())
                        .collect(),
                    said_gone: self
                        .unknown_drives
                        .iter()
                        .filter(|(_, said)| **said)
                        .map(|(folder, _)| folder.clone())
                        .collect(),
                }
            });
        }
        let some = !self.ticked.is_empty();
        let words = format!("Combine the {} ticked\u{2026}", self.ticked.len());
        if some && ui.button(words).clicked() {
            self.asking = true;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(old: i64, from: &str, was: &str) -> ProbableMatch {
        ProbableMatch {
            old,
            old_path: format!("{from}/Game {old}.zip").into(),
            new_path: format!("/games/nes/Game {old}.zip").into(),
            old_folder: from.into(),
            new_folder: "/games/nes".into(),
            size_bytes: 10,
            same_date: false,
            old_system: Some(was.into()),
            new_system: Some("NES".into()),
            removed_folder: from.starts_with("/gone").then(|| "/gone".into()),
            storage_unknown: false,
        }
    }

    fn drawn(review: &mut Review) -> String {
        let context = egui::Context::default();
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                review.body(ui);
                assert!(review.actions(ui).is_none());
            });
        });
        format!("{:?}", output.shapes)
    }

    #[test]
    fn nothing_is_ticked_beforehand_and_the_page_names_what_was_not_checked() {
        let mut review = Review::new(vec![
            found(1, "/gone/snes", "SNES"),
            found(2, "/games/old", "NES"),
            found(3, "/games/old", "NES"),
        ]);
        assert!(review.ticked.is_empty());
        assert_eq!(review.groups.len(), 2);
        assert_eq!(review.groups[0].games.len(), 2, "the largest first");
        let shapes = drawn(&mut review);
        for words in [
            "3 old records may be",
            "contents were never compared",
            "Artwork was not checked",
            "Listed as SNES before and as NES now",
            "You need not go through them",
        ] {
            assert!(shapes.contains(words), "{words}");
        }
        assert!(!shapes.contains("Combine the"), "no action before a tick");
        review.ticked.insert(0);
        assert!(drawn(&mut review).contains("Combine the 1 ticked"));
        review.asking = true;
        let shapes = drawn(&mut review);
        assert!(shapes.contains("Combine 1 old records") && shapes.contains("another system"));
        assert!(drawn(&mut Review::new(Vec::new())).contains("no probable matches"));
    }

    #[test]
    fn an_unknown_drive_is_said_and_its_games_wait_for_the_persons_answer() {
        let mut unknown = found(1, "/gone/snes", "NES");
        unknown.storage_unknown = true;
        let mut review = Review::new(vec![unknown, found(2, "/games/old", "NES")]);
        let shapes = drawn(&mut review);
        assert!(shapes.contains("never recorded which drive /gone was on"));
        assert!(shapes.contains(
            "I know that the drive of /gone is connected and that the files of these 1 records"
        ));
        let waits = |review: &Review| {
            let answers = review.groups.iter().map(|group| review.answered(group));
            answers.filter(|answered| !answered).count()
        };
        assert_eq!(waits(&review), 1);
        review.unknown_drives.insert("/gone".into(), true);
        assert_eq!(waits(&review), 0);
    }

    #[test]
    fn a_row_names_the_removed_folder_and_both_systems() {
        assert_eq!(
            row_words(&found(1, "/gone/snes", "SNES")),
            "from the removed folder /gone, not found there now: same name and size, contents never compared. \
             Listed as SNES before and as NES now"
        );
        assert_eq!(
            row_words(&found(2, "/games/old", "NES")),
            "not found there now: same name and size, contents never compared"
        );
    }
}
