//! "Your systems": one row per system at the top of the page, with the state of
//! its catalogue and where its games stand.
//!
//! Nothing is counted here. The games come from the one shared count, in the
//! very parts Identify Games shows ([`Tally`]), so the pages cannot disagree;
//! the catalogue state from the coverage the page already reads on a worker.
use super::*;
use crate::gui_v2::{Tally, UNKNOWN_PLATFORM};
use crate::ui::layout::NestedScroll;
use archivefs_core::dat::catalogue_recognition::same_platform;
use archivefs_core::dat::catalogue_support::{CatalogueSupport, arcade_machine};
use archivefs_core::dat::consulted_lists::{LeftOut, SystemLists};
use std::collections::BTreeMap;

const ADD_YOURSELF: &str = "Add this file yourself";
const NOT_NEEDED: &str = "No catalogue needed";

#[derive(Debug, Clone, PartialEq)]
pub(super) struct SystemRow {
    pub(super) name: String,
    pub(super) catalogue: String,
    /// What to do about it, in a sentence; shown on hover.
    pub(super) explanation: String,
    pub(super) link: Option<&'static str>,
    /// `None`: the games are not counted yet.
    pub(super) tally: Option<Tally>,
    /// Why games were never checked, and what "Other" is made of.
    pub(super) detail: String,
    pub(super) lists: SystemLists,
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

/// What "Not confirmed" and "Other" are made of.
fn detail(tally: &Tally) -> String {
    [
        ("Of a kind none of its lists covers", tally.kind_not_listed),
        ("Identified by ScummVM itself", tally.by_scummvm),
        ("System not known yet", tally.no_system),
    ]
    .into_iter()
    .filter(|(_, count)| *count > 0)
    .map(|(words, count)| format!("{words}: {count}"))
    .collect::<Vec<_>>()
    .join("\n")
}

fn add(into: &mut Tally, more: &Tally) {
    into.games += more.games;
    into.identified += more.identified;
    into.by_scummvm += more.by_scummvm;
    into.choose += more.choose;
    into.not_confirmed += more.not_confirmed;
    into.not_listed += more.not_listed;
    into.not_checked += more.not_checked;
    into.check_again += more.check_again;
    into.out_of_reach += more.out_of_reach;
    into.no_catalogue += more.no_catalogue;
    into.no_system += more.no_system;
    into.kind_not_listed += more.kind_not_listed;
    into.title_known += more.title_known;
}

/// The headings of the figures, in the words of Identify Games.
const FIGURES: [&str; 11] = [
    "Games",
    "Content-verified",
    "Need you",
    "Awaiting first check",
    "To be checked again",
    "Cannot be reached",
    "Without a suitable catalogue",
    "No catalogue match",
    "Not confirmed",
    "Other",
    "Title known, not verified",
];

/// The figures of a row, as [`FIGURES`] names them. All between the first and
/// the last add up to the first; the last is a part of those not verified.
fn figures(tally: &Tally) -> [usize; 11] {
    [
        tally.games,
        tally.identified,
        tally.choose,
        tally.first_check(),
        tally.check_again,
        tally.out_of_reach,
        tally.no_catalogue,
        tally.not_listed,
        tally.not_confirmed,
        tally.by_scummvm + tally.no_system,
        tally.title_known,
    ]
}

/// The figures worth a column: games, verified, and what any system has.
fn columns(rows: &[&SystemRow]) -> Vec<usize> {
    let any = |column: usize| {
        rows.iter()
            .filter_map(|row| row.tally.as_ref())
            .any(|tally| figures(tally)[column] > 0)
    };
    (0..FIGURES.len())
        .filter(|column| *column < 2 || any(*column))
        .collect()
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
    by_system: Option<&BTreeMap<String, Tally>>,
) -> Vec<SystemRow> {
    let mut left: BTreeMap<&String, &Tally> = by_system
        .map(|all| all.iter().collect())
        .unwrap_or_default();
    let mut rows = Vec::new();
    for system in coverage {
        let name = &system.support.platform;
        let mut tally = Tally::default();
        left.retain(|counted, its| {
            let this = same_platform(counted, name);
            if this {
                add(&mut tally, its);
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
            tally: by_system.map(|_| tally),
            detail: detail(&tally),
            lists: system.lists.clone(),
        });
    }
    // Counted games the coverage has no system for are shown too, so the rows
    // add up to the whole collection.
    for (system, tally) in left {
        let name = if system == UNKNOWN_PLATFORM {
            "System not known yet".to_owned()
        } else {
            system.clone()
        };
        rows.push(SystemRow {
            name,
            catalogue: "—".to_owned(),
            explanation: String::new(),
            link: None,
            tally: Some(*tally),
            detail: detail(tally),
            lists: SystemLists::default(),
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
    let tally = row.tally.unwrap_or_default();
    found
        && match filter {
            Filter::All => true,
            Filter::NeedsCatalogue => row.catalogue != "Installed" && row.catalogue != NOT_NEEDED,
            Filter::HasUnidentified => {
                tally.not_listed + tally.not_checked + tally.no_catalogue + tally.not_confirmed > 0
            }
            Filter::NeedsChoice => tally.choose > 0,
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
    let rows = rows(&view.catalogue_coverage, view.system_tallies.as_deref());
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
        } else if view.system_tallies.is_none() && !rows.is_empty() {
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
        let columns = columns(&shown);
        egui::ScrollArea::both()
            .id_salt("your-systems")
            // Its own height, not what the window has left: that changes while
            // the page is scrolled, and everything below would jump.
            .boxed(320.0)
            .show(ui, |ui| {
                egui::Grid::new("your-systems-grid")
                    .striped(true)
                    .num_columns(3 + columns.len())
                    .show(ui, |ui| {
                        for heading in ["System", "Catalogue", "Lists used"] {
                            ui.strong(heading);
                        }
                        for column in &columns {
                            let heading = ui.strong(FIGURES[*column]);
                            if *column == FIGURES.len() - 1 {
                                heading.on_hover_text(
                                    "These games are already in the other columns; do not add \
                                     them again. Their title is known, but it was not verified \
                                     by reading the game.",
                                );
                            }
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
                            match row.tally {
                                Some(tally) => {
                                    let figures = figures(&tally);
                                    for column in &columns {
                                        let cell = ui.label(figures[*column].to_string());
                                        if !row.detail.is_empty() {
                                            cell.on_hover_text(&row.detail);
                                        }
                                    }
                                }
                                None => {
                                    for _ in &columns {
                                        ui.weak("…");
                                    }
                                }
                            }
                            ui.end_row();
                        }
                    });
            });
        for (row, files) in shown.iter().filter_map(|row| {
            let files = row.tally?.kind_not_listed;
            (files > 0).then_some((row, files))
        }) {
            ui.horizontal_wrapped(|ui| {
                ui.label(kind_not_listed_sentence(&row.name, files));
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
        .boxed(260.0)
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

    fn tally(identified: usize, not_listed: usize, no_catalogue: usize) -> Tally {
        Tally {
            games: identified + not_listed + no_catalogue,
            identified,
            not_listed,
            no_catalogue,
            ..Default::default()
        }
    }

    #[test]
    fn the_rows_add_up_to_the_whole_collection() {
        let nes = Tally {
            games: 36,
            identified: 1,
            by_scummvm: 2,
            choose: 3,
            not_confirmed: 4,
            not_listed: 5,
            not_checked: 6,
            check_again: 3,
            out_of_reach: 2,
            no_catalogue: 7,
            no_system: 8,
            title_known: 9,
            ..Default::default()
        };
        let counted = BTreeMap::from([
            ("NES".to_owned(), nes),
            ("PlayStation".to_owned(), tally(5, 0, 0)),
            (UNKNOWN_PLATFORM.to_owned(), tally(0, 0, 7)),
        ]);
        let rows = rows(&[covered("NES"), covered("Amiga")], Some(&counted));
        let games: usize = rows.iter().map(|r| r.tally.unwrap().games).sum();
        assert_eq!(
            games,
            counted.values().map(|tally| tally.games).sum::<usize>()
        );
        let nes = rows.iter().find(|r| r.name == "NES").unwrap();
        let [games, parts @ .., titles] = figures(&nes.tally.unwrap());
        assert_eq!(titles, 9);
        assert_eq!(parts, [1, 3, 1, 3, 2, 7, 5, 4, 10]);
        assert_eq!(parts.iter().sum::<usize>(), games);
        // Nothing stands in a column that is all zeros.
        assert_eq!(columns(&[nes]).len(), FIGURES.len());
        let psx = rows.iter().find(|r| r.name == "PlayStation").unwrap();
        assert_eq!(columns(&[psx]), [0, 1]);
        assert!(rows.iter().any(|r| r.name == "System not known yet"));
        assert!(rows.iter().any(|r| r.name == "PlayStation"));
    }

    #[test]
    fn files_of_a_kind_no_list_covers_are_counted_and_lead_to_the_lists() {
        let amiga = Tally {
            games: 3,
            not_confirmed: 3,
            kind_not_listed: 2,
            ..Default::default()
        };
        let counted = BTreeMap::from([("Amiga".to_owned(), amiga)]);
        let rows = rows(&[covered("Amiga")], Some(&counted));
        assert_eq!(rows[0].tally.unwrap().kind_not_listed, 2);
        assert!(rows[0].detail.contains("none of its lists covers: 2"));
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
        assert_eq!(rows[0].tally, None);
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
        let counted = BTreeMap::from([("NES".to_owned(), tally(1, 0, 0))]);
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
