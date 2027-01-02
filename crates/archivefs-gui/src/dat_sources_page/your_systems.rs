//! "Your systems": one row per system at the top of the page, with the state of
//! its catalogue and where its games stand.
//!
//! Nothing is counted here. The games come from the one shared count
//! (`collection_counts`, the parts the identification line already holds) and
//! the catalogue state from the coverage the page already reads on a worker.
use super::*;
use archivefs_core::dat::catalogue_recognition::same_platform;
use archivefs_core::dat::catalogue_support::{CatalogueSupport, arcade_machine};
use archivefs_core::dat::collection_counts::{Buckets, REASON_FORMAT_NOT_COVERED, WaitingFor};
use archivefs_core::dat::consulted_lists::{LeftOut, SystemLists};
use std::collections::BTreeMap;

const NO_SYSTEM: &str = "(no system)";
const ADD_YOURSELF: &str = "Add this file yourself";
const NOT_NEEDED: &str = "No catalogue needed";

/// Where a system's games stand. The five add up to its games.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Standing {
    pub(super) verified: usize,
    pub(super) no_match: usize,
    pub(super) never_checked: usize,
    pub(super) needs_choice: usize,
    /// Arcade sets, ScummVM games, and results that are not settled or current.
    pub(super) other: usize,
}

impl Standing {
    fn of(parts: &Buckets) -> Self {
        let never_checked = parts.ready_to_check + parts.tried_again_later + parts.waiting_total();
        let shown = parts.verified + parts.checked_no_match + never_checked + parts.needs_choice;
        Self {
            verified: parts.verified,
            no_match: parts.checked_no_match,
            never_checked,
            needs_choice: parts.needs_choice,
            other: parts.current_games.saturating_sub(shown),
        }
    }

    pub(super) fn games(&self) -> usize {
        self.verified + self.no_match + self.never_checked + self.needs_choice + self.other
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct SystemRow {
    pub(super) name: String,
    pub(super) catalogue: String,
    /// What to do about it, in a sentence; shown on hover.
    pub(super) explanation: String,
    pub(super) link: Option<&'static str>,
    /// `None`: the games are not counted yet.
    pub(super) standing: Option<Standing>,
    /// Why games were never checked, and what "Other" is made of.
    pub(super) detail: String,
    pub(super) lists: SystemLists,
    /// Files of a kind none of its lists names (Amiga hard-disk images, say).
    pub(super) kind_not_listed: usize,
}

fn state_words(state: CatalogueSupport) -> &'static str {
    match state {
        CatalogueSupport::InstalledWorking => "Installed",
        CatalogueSupport::AvailableNotInstalled => "Available to install",
        CatalogueSupport::FailedSource => "Download failed",
        CatalogueSupport::ManualImportOnly => ADD_YOURSELF,
        CatalogueSupport::NoKnownCatalogue => "None known",
    }
}

fn detail(parts: &Buckets) -> String {
    let mut lines = Vec::new();
    for (why, count) in &parts.waiting {
        let words = match why {
            WaitingFor::SystemKnown => "system not known yet",
            WaitingFor::Catalogue => "no usable catalogue installed",
            WaitingFor::FileAccess => "file not reachable now",
            WaitingFor::NetworkStorage => "on storage read only when you ask",
        };
        lines.push(format!("Never checked, {words}: {count}"));
    }
    for (words, count) in [
        ("ready to check", parts.ready_to_check),
        ("will be tried again", parts.tried_again_later),
    ] {
        if count > 0 {
            lines.push(format!("Never checked, {words}: {count}"));
        }
    }
    for (words, count) in [
        ("Arcade sets checked as sets", parts.arcade_sets_checked),
        ("Recognised by ScummVM", parts.identified_by_scummvm),
        ("Checked, not settled", parts.checked_unsettled),
        ("To be checked again", parts.needs_checking_again),
        ("No longer at its old place", parts.file_moved),
    ] {
        if count > 0 {
            lines.push(format!("Other, {words}: {count}"));
        }
    }
    lines.join("\n")
}

fn add(into: &mut Buckets, more: &Buckets) {
    into.current_games += more.current_games;
    into.verified += more.verified;
    into.identified_by_scummvm += more.identified_by_scummvm;
    into.arcade_sets_checked += more.arcade_sets_checked;
    into.checked_no_match += more.checked_no_match;
    into.checked_unsettled += more.checked_unsettled;
    into.needs_choice += more.needs_choice;
    into.file_moved += more.file_moved;
    into.needs_checking_again += more.needs_checking_again;
    into.ready_to_check += more.ready_to_check;
    into.tried_again_later += more.tried_again_later;
    for (why, count) in &more.waiting {
        *into.waiting.entry(*why).or_default() += count;
    }
    for (why, count) in &more.unsettled_reasons {
        *into.unsettled_reasons.entry(why.clone()).or_default() += count;
    }
}

fn kind_not_listed(parts: &Buckets) -> usize {
    parts
        .unsettled_reasons
        .get(REASON_FORMAT_NOT_COVERED)
        .copied()
        .unwrap_or_default()
}

/// The next step for files no installed list can name.
fn kind_not_listed_sentence(system: &str, files: usize) -> String {
    let which = if files == 1 {
        "1 file is of a kind".to_owned()
    } else {
        format!("{files} files are of a kind")
    };
    format!(
        "{system}: {which} none of the installed lists covers. Checking again will not help; \
         a list for that kind of file would."
    )
}

/// One row for each system the library or the count knows, by name.
pub(super) fn rows(
    coverage: &[update_all::CoverageRow],
    by_system: Option<&BTreeMap<String, Buckets>>,
) -> Vec<SystemRow> {
    let mut left: BTreeMap<&String, &Buckets> = by_system
        .map(|all| all.iter().collect())
        .unwrap_or_default();
    let mut rows = Vec::new();
    for system in coverage {
        let name = &system.support.platform;
        let mut parts = Buckets::default();
        left.retain(|counted, its| {
            let this = same_platform(counted, name);
            if this {
                add(&mut parts, its);
            }
            !this
        });
        let state = system.support.state;
        // ScummVM recognises its own games, whatever the coverage says of it.
        // An arcade list that is there or wanted is still named.
        let not_needed = same_platform(name, "ScummVM")
            || (arcade_machine(name).is_some()
                && system.needed.is_none()
                && state != CatalogueSupport::InstalledWorking);
        let (catalogue, explanation) = if not_needed {
            (
                NOT_NEEDED.to_owned(),
                "Arcade sets are named by their set, and ScummVM recognises its own games."
                    .to_owned(),
            )
        } else if let Some(needed) = &system.needed {
            let how = match (
                state == CatalogueSupport::InstalledWorking,
                needed.automatic,
            ) {
                (true, true) => "Installed; main list not there",
                (true, false) => "Installed; add the main list yourself",
                (false, true) => "Main list not there yet",
                (false, false) => ADD_YOURSELF,
            };
            (how.to_owned(), format!("{}. {}", needed.name, needed.why))
        } else {
            (
                state_words(state).to_owned(),
                system.support.explanation.clone(),
            )
        };
        rows.push(SystemRow {
            name: name.clone(),
            catalogue,
            explanation,
            link: system
                .needed
                .as_ref()
                .map_or(system.support.source_link, |needed| needed.source_link),
            standing: by_system.map(|_| Standing::of(&parts)),
            detail: detail(&parts),
            lists: system.lists.clone(),
            kind_not_listed: kind_not_listed(&parts),
        });
    }
    // Counted games the coverage has no system for are shown too, so the rows
    // add up to the whole collection.
    for (system, parts) in left {
        let name = if system == NO_SYSTEM {
            "System not known yet".to_owned()
        } else {
            system.clone()
        };
        rows.push(SystemRow {
            name,
            catalogue: "—".to_owned(),
            explanation: String::new(),
            link: None,
            standing: Some(Standing::of(parts)),
            detail: detail(parts),
            lists: SystemLists::default(),
            kind_not_listed: kind_not_listed(parts),
        });
    }
    rows.sort_by_key(|row| row.name.to_lowercase());
    rows
}

pub(super) fn matches(row: &SystemRow, search: &str, filter: Filter) -> bool {
    let found = search.trim().is_empty()
        || row
            .name
            .to_lowercase()
            .contains(&search.trim().to_lowercase());
    let standing = row.standing.unwrap_or_default();
    found
        && match filter {
            Filter::All => true,
            Filter::NeedsCatalogue => row.catalogue != "Installed" && row.catalogue != NOT_NEEDED,
            Filter::HasUnidentified => {
                standing.no_match + standing.never_checked + row.kind_not_listed > 0
            }
            Filter::NeedsChoice => standing.needs_choice > 0,
        }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Filter {
    #[default]
    All,
    NeedsCatalogue,
    HasUnidentified,
    NeedsChoice,
}

impl Filter {
    const EVERY: [Self; 4] = [
        Self::All,
        Self::NeedsCatalogue,
        Self::HasUnidentified,
        Self::NeedsChoice,
    ];

    fn words(self) -> &'static str {
        match self {
            Self::All => "All systems",
            Self::NeedsCatalogue => "Catalogue to get",
            Self::HasUnidentified => "Unidentified games",
            Self::NeedsChoice => "Needs your choice",
        }
    }
}

pub(super) fn show(ui: &mut egui::Ui, view: &DatSourcesPageView, ui_state: &mut DatSourcesPageUi) {
    let rows = rows(&view.catalogue_coverage, view.system_parts.as_deref());
    widgets::full_width_card(ui, |ui| {
        ui.label(egui::RichText::new("Your systems").size(18.0).strong());
        if view.coverage_unreadable {
            ui.label(if rows.is_empty() {
                "Your library could not be read, so your systems are not listed. Nothing was changed. Close and reopen EmuWiz to try again."
            } else {
                "Your library could not be read just now. These are the figures from before."
            });
        } else if view.coverage_loading {
            ui.weak("Counting your library…");
        } else if view.system_parts.is_none() && !rows.is_empty() {
            ui.weak("Your games are still being checked over; the figures follow.");
        }
        if rows.is_empty() {
            if !view.coverage_loading && !view.coverage_unreadable {
                ui.weak("No systems yet. Add your games and they are listed here.");
            }
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Find a system");
            ui.text_edit_singleline(&mut ui_state.system_search);
            for filter in Filter::EVERY {
                ui.selectable_value(&mut ui_state.system_filter, filter, filter.words());
            }
        });
        let shown: Vec<_> = rows
            .iter()
            .filter(|row| matches(row, &ui_state.system_search, ui_state.system_filter))
            .collect();
        if shown.is_empty() {
            ui.weak("No system matches.");
        }
        egui::ScrollArea::both()
            .id_salt("your-systems")
            .max_height(320.0)
            // Low on the page no height is left over, and the rows would be
            // cut off below the headings.
            .min_scrolled_height(320.0)
            .show(ui, |ui| {
                egui::Grid::new("your-systems-grid")
                    .striped(true)
                    .num_columns(9)
                    .show(ui, |ui| {
                        for heading in [
                            "System",
                            "Catalogue",
                            "Lists used",
                            "Games",
                            "Verified",
                            "No match",
                            "Never checked",
                            "Needs choice",
                            "Other",
                        ] {
                            ui.strong(heading);
                        }
                        ui.end_row();
                        for row in &shown {
                            ui.label(&row.name);
                            let catalogue = match row.link {
                                Some(link) if row.catalogue != "Installed" => {
                                    ui.hyperlink_to(&row.catalogue, link)
                                }
                                _ => ui.label(&row.catalogue),
                            };
                            if !row.explanation.is_empty() {
                                catalogue.on_hover_text(&row.explanation);
                            }
                            let installed = row.lists.asked.len() + row.lists.left_out.len();
                            if installed == 0 {
                                ui.weak("—");
                            } else {
                                let open = ui_state.system_lists.as_ref() == Some(&row.name);
                                let words = format!("{} of {installed}", row.lists.asked.len());
                                if ui
                                    .selectable_label(open, words)
                                    .on_hover_text(
                                        "Show which lists are used, and why others are not",
                                    )
                                    .clicked()
                                {
                                    ui_state.system_lists = (!open).then(|| row.name.clone());
                                }
                            }
                            match row.standing {
                                Some(standing) => {
                                    for count in [
                                        standing.games(),
                                        standing.verified,
                                        standing.no_match,
                                        standing.never_checked,
                                        standing.needs_choice,
                                        standing.other,
                                    ] {
                                        let cell = ui.label(count.to_string());
                                        if !row.detail.is_empty() {
                                            cell.on_hover_text(&row.detail);
                                        }
                                    }
                                }
                                None => {
                                    for _ in 0..6 {
                                        ui.weak("…");
                                    }
                                }
                            }
                            ui.end_row();
                        }
                    });
            });
        for row in shown.iter().filter(|row| row.kind_not_listed > 0) {
            ui.horizontal_wrapped(|ui| {
                ui.label(kind_not_listed_sentence(&row.name, row.kind_not_listed));
                if ui.button("Show its lists").clicked() {
                    ui_state.system_lists = Some(row.name.clone());
                }
            });
        }
        if let Some(row) = rows
            .iter()
            .find(|row| ui_state.system_lists.as_ref() == Some(&row.name))
        {
            ui.separator();
            ui.strong(format!("Lists for {}", row.name));
            show_lists(ui, &row.name, &row.lists);
        }
    });
    ui.add_space(8.0);
}

/// The lists a system's games are checked against, and the others by reason.
pub(super) fn show_lists(ui: &mut egui::Ui, system: &str, lists: &SystemLists) {
    egui::ScrollArea::vertical()
        .id_salt("your-systems-lists")
        .max_height(260.0)
        // Below the window's edge nothing is left over: without this the page
        // gives the lists the height of one line.
        .min_scrolled_height(260.0)
        .show(ui, |ui| {
            let names = |ui: &mut egui::Ui, heading: String, names: Vec<String>| {
                egui::CollapsingHeader::new(heading)
                    .id_salt((system, names.first()))
                    .default_open(names.len() <= 8)
                    .show(ui, |ui| {
                        for name in names {
                            ui.label(name);
                        }
                    });
            };
            if lists.asked.is_empty() {
                ui.label("No list is used for these games.");
            } else {
                let asked = lists.asked.iter().map(|list| {
                    if list.extras {
                        format!("{} (extras)", list.name)
                    } else {
                        list.name.clone()
                    }
                });
                names(
                    ui,
                    format!("Used when games are checked ({})", lists.asked.len()),
                    asked.collect(),
                );
            }
            let mut by_reason: BTreeMap<&LeftOut, Vec<String>> = BTreeMap::new();
            for (why, name) in &lists.left_out {
                by_reason.entry(why).or_default().push(name.clone());
            }
            for (why, left) in by_reason {
                names(
                    ui,
                    format!("Not used ({}): {}", left.len(), why.words()),
                    left,
                );
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::dat::catalogue_support::platform_catalogue_support;

    fn covered(system: &str) -> update_all::CoverageRow {
        update_all::CoverageRow {
            games: 1,
            support: platform_catalogue_support(system, &Default::default(), &Default::default()),
            needed: None,
            lists: Default::default(),
        }
    }

    fn parts(verified: usize, no_match: usize, waiting: usize, unsettled: usize) -> Buckets {
        let mut parts = Buckets {
            current_games: verified + no_match + waiting + unsettled,
            verified,
            checked_no_match: no_match,
            checked_unsettled: unsettled,
            ..Default::default()
        };
        if waiting > 0 {
            parts.waiting.insert(WaitingFor::Catalogue, waiting);
        }
        parts
    }

    #[test]
    fn the_rows_add_up_to_the_whole_collection() {
        let counted = BTreeMap::from([
            ("NES".to_owned(), parts(3, 2, 1, 4)),
            ("PlayStation".to_owned(), parts(5, 0, 0, 0)),
            (NO_SYSTEM.to_owned(), parts(0, 0, 7, 0)),
        ]);
        let rows = rows(&[covered("NES"), covered("Amiga")], Some(&counted));
        let games: usize = rows.iter().map(|r| r.standing.unwrap().games()).sum();
        assert_eq!(
            games,
            counted.values().map(|p| p.current_games).sum::<usize>()
        );
        let nes = rows
            .iter()
            .find(|r| r.name == "NES")
            .unwrap()
            .standing
            .unwrap();
        assert_eq!(
            (nes.verified, nes.no_match, nes.never_checked, nes.other),
            (3, 2, 1, 4)
        );
        assert!(rows.iter().any(|r| r.name == "System not known yet"));
        assert!(rows.iter().any(|r| r.name == "PlayStation"));
    }

    #[test]
    fn files_of_a_kind_no_list_covers_are_counted_and_lead_to_the_lists() {
        // The words a check saves, through the shared reading of them.
        let reason = archivefs_core::dat::collection_counts::plain_unsettled_reason(
            "Format not represented by this catalogue or unsupported container",
        );
        let mut amiga = parts(0, 0, 0, 3);
        amiga.unsettled_reasons = BTreeMap::from([(reason, 2), ("another".to_owned(), 1)]);
        let counted = BTreeMap::from([("Amiga".to_owned(), amiga)]);
        let rows = rows(&[covered("Amiga")], Some(&counted));
        assert_eq!(rows[0].kind_not_listed, 2);
        assert!(matches(&rows[0], "", Filter::HasUnidentified));
        assert!(
            kind_not_listed_sentence("Amiga", 2)
                .starts_with("Amiga: 2 files are of a kind none of the installed lists covers.")
        );
        assert!(kind_not_listed_sentence("Amiga", 1).starts_with("Amiga: 1 file is of a kind"));
    }

    #[test]
    fn nothing_is_shown_as_zero_before_the_count_arrives() {
        let rows = rows(&[covered("NES")], None);
        assert_eq!(rows[0].standing, None);
    }

    #[test]
    fn an_installed_list_is_not_hidden_by_a_missing_main_list() {
        let mut row = covered("NES");
        row.support.state = CatalogueSupport::InstalledWorking;
        row.needed =
            archivefs_core::dat::catalogue_support::needed_catalogue("NES", &Default::default());
        assert!(row.needed.is_some());
        let rows = rows(&[row], None);
        assert!(
            rows[0].catalogue.starts_with("Installed;"),
            "{}",
            rows[0].catalogue
        );
        assert!(matches(&rows[0], "", Filter::NeedsCatalogue));
    }

    #[test]
    fn scummvm_is_not_shown_as_missing_a_catalogue() {
        let rows = rows(&[covered("ScummVM")], None);
        assert_eq!(rows[0].catalogue, NOT_NEEDED);
        assert!(!matches(&rows[0], "", Filter::NeedsCatalogue));
    }

    #[test]
    fn a_systems_lists_open_with_the_reason_for_each_left_out() {
        use archivefs_core::dat::consulted_lists::AskedList;
        let mut row = covered("NES");
        row.lists = SystemLists {
            asked: vec![AskedList {
                name: "Main list".into(),
                extras: false,
            }],
            left_out: vec![(LeftOut::Off, "Other list".into())],
        };
        let rows = rows(&[row], None);
        let context = egui::Context::default();
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default()
                .show(context, |ui| show_lists(ui, &rows[0].name, &rows[0].lists));
        });
        let drawn = format!("{:?}", output.shapes);
        for wanted in ["Main list", "Other list", "Turned off"] {
            assert!(drawn.contains(wanted), "{wanted}");
        }
    }

    #[test]
    fn search_and_filters_narrow_the_rows() {
        let counted = BTreeMap::from([("NES".to_owned(), parts(1, 0, 0, 0))]);
        let rows = rows(&[covered("NES")], Some(&counted));
        assert!(matches(&rows[0], "ne", Filter::All));
        assert!(!matches(&rows[0], "amiga", Filter::All));
        assert!(!matches(&rows[0], "", Filter::HasUnidentified));
        assert!(!matches(&rows[0], "", Filter::NeedsChoice));
    }

    #[test]
    fn the_rows_are_drawn_when_the_table_is_low_on_the_page() {
        let card_height = |systems: &[&str]| {
            let folder = tempfile::tempdir().unwrap();
            let mut view = DatSourcesPageState::load_with_transaction_dir(
                folder.path().join("dat_sources.toml"),
                Vec::new(),
                TrustedRoots::none(),
                folder.path().to_path_buf(),
            )
            .view();
            view.catalogue_coverage = systems.iter().map(|system| covered(system)).collect();
            let mut ui_state = DatSourcesPageUi::default();
            let context = egui::Context::default();
            let mut height = 0.0;
            // The later frames have the sizes the first one measured.
            for _ in 0..3 {
                let _ = context.run(egui::RawInput::default(), |context| {
                    egui::CentralPanel::default().show(context, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(40.0)
                            .show(ui, |ui| {
                                height = ui
                                    .scope(|ui| show(ui, &view, &mut ui_state))
                                    .response
                                    .rect
                                    .height();
                            });
                    });
                });
            }
            height
        };
        // Each further row makes the card taller; cut off, they would not.
        let (few, more) = (
            card_height(&["Amiga", "NES", "SNES"]),
            card_height(&["Amiga", "NES", "SNES", "Game Boy", "PlayStation"]),
        );
        assert!(more > few + 30.0, "{few} {more}");
    }

    #[test]
    fn opened_lists_keep_their_height_at_the_bottom_of_the_window() {
        use archivefs_core::dat::consulted_lists::AskedList;
        let lists = SystemLists {
            asked: (0..8)
                .map(|number| AskedList {
                    name: format!("List {number}"),
                    extras: false,
                })
                .collect(),
            left_out: Vec::new(),
        };
        let mut height = 0.0;
        let context = egui::Context::default();
        // The second frame has the sizes the first one measured.
        for _ in 0..2 {
            let _ = context.run(egui::RawInput::default(), |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(40.0)
                        .show(ui, |ui| {
                            height = ui
                                .scope(|ui| show_lists(ui, "NES", &lists))
                                .response
                                .rect
                                .height();
                        });
                });
            });
        }
        assert!(height > 120.0, "{height}");
    }
}
