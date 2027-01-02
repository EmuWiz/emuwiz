//! "Your systems": one row per system at the top of the page, with the state of
//! its catalogue and where its games stand.
//!
//! Nothing is counted here. The games come from the one shared count, in the
//! very parts Identify Games shows ([`Tally`]), so the pages cannot disagree;
//! the catalogue state from the coverage the page already reads on a worker.
use super::*;
use crate::dat_coverage_panel::thousands;
use crate::gui_v2::{Tally, UNKNOWN_PLATFORM};
use crate::ui::layout::NestedScroll;
use archivefs_core::SetLacks;
use archivefs_core::dat::catalogue_recognition::same_platform;
use archivefs_core::dat::catalogue_selection::managed_dat_audit_source_id;
use archivefs_core::dat::catalogue_support::{CatalogueSupport, arcade_machine};
use archivefs_core::dat::consulted_lists::{InstalledList, LeftOut, ListProvider, SystemLists};
use archivefs_core::platform::display_name_for;
use std::collections::{BTreeMap, BTreeSet};

const ADD_YOURSELF: &str = "Add this file yourself";
const NOT_NEEDED: &str = "No catalogue needed";

#[derive(Debug, Clone, PartialEq)]
pub(super) struct SystemRow {
    /// The library's own word for the system; [`Self::title`] is shown.
    pub(super) name: String,
    /// Its files in the library, and how many each provider's lists verified.
    pub(super) files: usize,
    pub(super) matched: BTreeMap<ListProvider, usize>,
    pub(super) unmatched: BTreeMap<ListProvider, BTreeMap<SetLacks, usize>>,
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

impl SystemRow {
    /// The ordinary name of the system.
    fn title(&self) -> &str {
        display_name_for(&self.name)
    }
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
    "Known by title only",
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

/// Where the games of a system stand, in a line: every figure that is not
/// zero, in the words of [`FIGURES`].
fn figures_line(tally: &Tally) -> String {
    let figures = figures(tally);
    let named = |column: usize| {
        (column == 1 || figures[column] > 0)
            .then(|| format!("{}: {}", FIGURES[column], thousands(figures[column])))
    };
    let last = FIGURES.len() - 1;
    let mut line: Vec<String> = vec![format!("{}: {}", FIGURES[0], thousands(figures[0]))];
    line.extend((1..last).filter_map(named));
    let mut line = line.join(" · ");
    if let Some(titles) = named(last) {
        line.push_str(&format!(" (of these, {})", titles.to_lowercase()));
    }
    line
}

/// One provider's lists of one system, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProviderLine {
    provider: ListProvider,
    lists: String,
    entries: String,
    coverage: String,
    updates: String,
}

fn day(unix: u64) -> String {
    format_unix_timestamp(unix).chars().take(10).collect()
}

/// How fresh a provider's lists are: the state of each list EmuWiz fetches,
/// and when a list added from a file was last read.
fn updates(lists: &[&InstalledList], view: &DatSourcesPageView) -> String {
    let mut words: BTreeSet<String> = BTreeSet::new();
    for list in lists.iter().filter(|list| list.managed.is_some()) {
        let id = list.managed.as_ref().map(managed_dat_audit_source_id);
        let Some(row) = view
            .managed_rows
            .iter()
            .chain(&view.redump_game_rows)
            .chain(&view.redump_bios_rows)
            .chain(&view.fbneo_rows)
            .find(|row| id == Some(managed_dat_audit_source_id(&row.source_id)))
        else {
            continue;
        };
        words.insert(match (&row.status, row.last_checked_unix) {
            // Installed, and nothing asked since EmuWiz was opened.
            (ManagedDatStatusView::Idle, Some(at)) => format!("Last checked {}", day(at)),
            (ManagedDatStatusView::Idle, None) => "Never checked for updates".to_owned(),
            (status, _) => managed_dat_status_presentation(status).0.to_owned(),
        });
        if row.update_policy == ManagedDatUpdatePolicy::Automatic {
            words.insert("updates itself".to_owned());
        }
    }
    let files = lists.iter().filter(|list| list.managed.is_none());
    match files.clone().filter_map(|list| list.checked_unix).max() {
        Some(at) => {
            words.insert(format!("Added from a file, last read {}", day(at)));
        }
        None if files.count() > 0 => {
            words.insert("Added from a file, not read yet".to_owned());
        }
        None => {}
    }
    words.into_iter().collect::<Vec<_>>().join("; ")
}

/// What the person would do something different about: find the other set,
/// find the missing file, or find a better copy.
fn lacks_words(lacks: SetLacks) -> &'static str {
    match lacks {
        SetLacks::AnotherSet => "need another set that is missing",
        SetLacks::OwnFile => "lack a file of their own",
        SetLacks::Doubtful => "recognised, a bad or doubtful copy",
    }
}

fn provider_lines(row: &SystemRow, view: &DatSourcesPageView) -> Vec<ProviderLine> {
    let mut by: BTreeMap<ListProvider, Vec<&InstalledList>> = BTreeMap::new();
    for list in &row.lists.installed {
        by.entry(list.provider).or_default().push(list);
    }
    // What a list no longer installed verified is still a fact.
    for provider in row.matched.keys().chain(row.unmatched.keys()) {
        by.entry(*provider).or_default();
    }
    by.into_iter()
        .map(|(provider, lists)| {
            let used: Vec<&InstalledList> = lists
                .iter()
                .copied()
                .filter(|list| list.left_out.is_none())
                .collect();
            // The same list added twice is one list with one set of entries.
            let once = |lists: &[&InstalledList]| -> BTreeSet<(String, Option<u64>)> {
                lists
                    .iter()
                    .map(|list| (list.name.to_lowercase(), list.entries))
                    .collect()
            };
            let different = once(&lists);
            let twice = lists.len() - different.len();
            let mut count = match (used.len(), lists.len()) {
                (_, 0) => "No list installed now".to_owned(),
                (0, all) => format!("{all} installed, not used"),
                (used, all) if used == all => format!("{all} used"),
                (used, all) => format!("{used} of {all} used"),
            };
            if twice > 0 {
                count.push_str(&format!(" ({twice} added twice)"));
            }
            let entries: u64 = different.iter().filter_map(|(_, entries)| *entries).sum();
            let matched = row.matched.get(&provider).copied().unwrap_or(0);
            let files = thousands(row.files);
            let coverage = if let Some(lacking) = row.unmatched.get(&provider) {
                let mut line = format!("{} of your {files} files matched", thousands(matched));
                for (lacks, sets) in lacking {
                    line.push_str(&format!("; {} {}", thousands(*sets), lacks_words(*lacks)));
                }
                line
            } else if matched > 0 {
                format!("{} of your {files} files matched", thousands(matched))
            } else if let (true, Some(why)) = (
                used.is_empty(),
                lists.iter().find_map(|list| list.left_out.as_ref()),
            ) {
                why.words().to_owned()
            } else {
                format!("None of your {files} files matched so far")
            };
            ProviderLine {
                provider,
                lists: count,
                entries: if entries > 0 {
                    format!("{} entries", thousands(entries as usize))
                } else if lists.is_empty() {
                    String::new()
                } else {
                    "Entries not counted yet".to_owned()
                },
                coverage,
                updates: updates(&lists, view),
            }
        })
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
            files: system.games,
            matched: system.matched.clone(),
            unmatched: system.unmatched.clone(),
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
            files: tally.games,
            matched: BTreeMap::new(),
            unmatched: BTreeMap::new(),
        });
    }
    rows.sort_by_key(|row| row.title().to_lowercase());
    rows
}

pub(super) fn matches(row: &SystemRow, search: &str, filter: Filter) -> bool {
    let wanted = search.trim().to_lowercase();
    let found = [row.name.as_str(), row.title()]
        .iter()
        .any(|name| name.to_lowercase().contains(&wanted));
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
            ui.ctx()
                .request_repaint_after(super::update_all::COVERAGE_RETRY);
            ui.label(if rows.is_empty() {
                "Your library could not be read, so your systems are not listed. Nothing was changed. EmuWiz tries again by itself."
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
        egui::ScrollArea::vertical()
            .id_salt("your-systems")
            // Its own height, not what the window has left: that changes while
            // the page is scrolled, and everything below would jump.
            .boxed(480.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for row in &shown {
                    show_one(ui, row, view, ui_state);
                    ui.separator();
                }
            });
    });
    ui.add_space(8.0);
}

/// One system: its name, where its games stand, and a line for each provider.
fn show_one(
    ui: &mut egui::Ui,
    row: &SystemRow,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(row.title()).size(16.0).strong());
        let catalogue = match row.link {
            Some(link) if row.catalogue != "Installed" => ui.hyperlink_to(&row.catalogue, link),
            _ => ui.weak(&row.catalogue),
        };
        if !row.explanation.is_empty() {
            catalogue.on_hover_text(&row.explanation);
        }
    });
    match &row.tally {
        Some(tally) => {
            let figures = ui.label(figures_line(tally));
            if !row.detail.is_empty() {
                figures.on_hover_text(&row.detail);
            }
        }
        None => {
            ui.weak("…");
        }
    }
    for line in &provider_lines(row, view) {
        // Wraps: a row wider than the window pushes the whole page out.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            ui.label(format!("    {}", line.provider.label()));
            for part in [&line.lists, &line.entries, &line.coverage] {
                if !part.is_empty() {
                    ui.label(part);
                }
            }
            ui.weak(&line.updates);
        });
    }
    if let Some(files) = row.tally.map(|tally| tally.kind_not_listed)
        && files > 0
    {
        ui.label(kind_not_listed_sentence(row.title(), files));
    }
    if !row.lists.installed.is_empty() {
        let open = ui_state.system_lists.as_ref() == Some(&row.name);
        let words = if open {
            "Hide its lists"
        } else {
            "Show its lists"
        };
        if ui.selectable_label(open, words).clicked() {
            ui_state.system_lists = (!open).then(|| row.name.clone());
        }
        if open {
            show_lists(ui, &row.name, &row.lists);
        }
    }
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
            matched: Default::default(),
            unmatched: Default::default(),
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
        let line = figures_line(&nes.tally.unwrap());
        for heading in &FIGURES[..FIGURES.len() - 1] {
            assert!(line.contains(heading), "{heading}: {line}");
        }
        assert!(
            line.ends_with("(of these, known by title only: 9)"),
            "{line}"
        );
        let psx = rows.iter().find(|r| r.name == "PlayStation").unwrap();
        // No figure that is zero is named.
        assert_eq!(
            figures_line(&psx.tally.unwrap()),
            "Games: 5 · Content-verified: 5"
        );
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
            ..Default::default()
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

    /// Owner, 2 January 2027: each provider beneath the system, with its
    /// entries, what it covers and how fresh it is.
    #[test]
    fn each_provider_has_its_own_line_beneath_the_system() {
        let list = |provider, name: &str, entries, left_out| InstalledList {
            provider,
            name: name.into(),
            entries: Some(entries),
            checked_unix: Some(1_766_016_000),
            managed: None,
            left_out,
        };
        let mut row = covered("Game Boy Color");
        row.games = 3_000;
        row.lists.installed = vec![
            list(ListProvider::NoIntro, "Game Boy Color", 2_038, None),
            list(ListProvider::NoIntro, "Game Boy Color", 2_038, None),
            list(ListProvider::Tosec, "Games - [GBC]", 2_040, None),
            list(ListProvider::Tosec, "Games - [GBX]", 34, None),
            list(ListProvider::Mame, "gbcolor", 1_718, Some(LeftOut::NotTied)),
        ];
        row.matched = BTreeMap::from([(ListProvider::NoIntro, 2_000)]);
        let rows = rows(&[row], None);
        assert_eq!(rows[0].title(), "Nintendo Game Boy Color");
        let folder = tempfile::tempdir().unwrap();
        let view = DatSourcesPageState::load_with_transaction_dir(
            folder.path().join("dat_sources.toml"),
            Vec::new(),
            TrustedRoots::none(),
            folder.path().to_path_buf(),
        )
        .view();
        let lines = provider_lines(&rows[0], &view);
        let of = |provider| lines.iter().find(|line| line.provider == provider).unwrap();
        assert_eq!(lines.len(), 3);

        let no_intro = of(ListProvider::NoIntro);
        assert_eq!(no_intro.lists, "2 used (1 added twice)");
        assert_eq!(no_intro.entries, "2,038 entries");
        assert_eq!(no_intro.coverage, "2,000 of your 3,000 files matched");
        assert_eq!(no_intro.updates, "Added from a file, last read 2025-12-18");

        let tosec = of(ListProvider::Tosec);
        assert_eq!(tosec.entries, "2,074 entries");
        assert_eq!(tosec.coverage, "None of your 3,000 files matched so far");

        // Sets that lack something are named, never called matched.
        let mut arcade = rows[0].clone();
        let lacks = BTreeMap::from([
            (SetLacks::AnotherSet, 1_000),
            (SetLacks::OwnFile, 50),
            (SetLacks::Doubtful, 9),
        ]);
        arcade.unmatched = BTreeMap::from([(ListProvider::Tosec, lacks)]);
        let lacking = provider_lines(&arcade, &view);
        let tosec = lacking
            .iter()
            .find(|line| line.provider == ListProvider::Tosec);
        assert_eq!(
            tosec.unwrap().coverage,
            "0 of your 3,000 files matched; 1,000 need another set that is missing; \
             50 lack a file of their own; 9 recognised, a bad or doubtful copy"
        );

        let mame = of(ListProvider::Mame);
        assert_eq!(mame.lists, "1 installed, not used");
        assert_eq!(mame.coverage, LeftOut::NotTied.words());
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

    /// A row wider than the window widens the page, and then every sentence
    /// below it is cut off as well.
    #[test]
    fn a_long_provider_line_stays_within_the_window() {
        let mut row = covered("PlayStation");
        row.games = 3_000;
        row.lists.installed = vec![InstalledList {
            provider: ListProvider::Redump,
            name: "Sony - PlayStation".into(),
            entries: Some(10_992),
            checked_unix: Some(1_766_016_000),
            managed: None,
            left_out: None,
        }];
        let folder = tempfile::tempdir().unwrap();
        let mut view = DatSourcesPageState::load_with_transaction_dir(
            folder.path().join("dat_sources.toml"),
            Vec::new(),
            TrustedRoots::none(),
            folder.path().to_path_buf(),
        )
        .view();
        view.catalogue_coverage = vec![row];
        // What is left beside the sidebar at 1280, and in a small window.
        for width in [1_000.0, 640.0, 460.0] {
            let mut ui_state = DatSourcesPageUi::default();
            let context = egui::Context::default();
            let (mut room, mut taken) = (0.0, 0.0);
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 900.0),
                    )),
                    ..Default::default()
                };
                let _ = context.run(input, |context| {
                    egui::CentralPanel::default().show(context, |ui| {
                        room = ui.max_rect().right();
                        let shown = ui.scope(|ui| show(ui, &view, &mut ui_state));
                        taken = shown.response.rect.right();
                    });
                });
            }
            assert!(taken <= room + 1.0, "{taken} of {room}");
        }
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
            ..Default::default()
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
