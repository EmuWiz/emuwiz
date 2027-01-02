//! "Why nothing is ready" on Rename Games: the games that cannot be renamed
//! yet, grouped by what is missing, one line per system and cause with its
//! count and the one action that resolves it here.
//!
//! Every cause comes from evidence the page already holds (each row's saved
//! check, read as [`CheckState`] by [`catalogue_route::state_of`]); nothing is
//! guessed. A game checked without a result is always offered Check Again.
//! Records whose file is no longer at their place (an older path, a moved
//! folder) are not games needing work: they are counted on a line of their
//! own that leads to Clean Up.

use std::collections::BTreeMap;

use archivefs_core::dat::game_check::CheckState;
use eframe::egui;

use super::RuleState;
use super::catalogue_route::{self, RouteAction};
use super::check_games::GameOutcome;
use crate::ui::page_kit;

/// What keeps a group of games from a verified name, in the order shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Cause {
    /// Not checked against a catalogue yet.
    NotChecked,
    /// On network storage: read only when asked.
    OnNetwork,
    /// Checked before; its lists changed since.
    CheckedBefore,
    /// Checked before; the file itself changed since.
    FileChanged,
    /// No usable catalogue for the system is installed.
    NoCatalogue,
    /// An installed catalogue would name it, but it is not used for the system.
    ListNotChosen,
    /// The installed lists do not list this kind of file.
    KindNotListed,
    /// The installed lists were read and do not have it.
    NotInLists,
    /// The lists could not settle it (several entries, or only in part).
    Unsettled,
}

/// One line: a system, a cause, how many games, and the installed lists
/// that would name them (for [`Cause::ListNotChosen`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Line {
    pub platform: String,
    pub cause: Cause,
    pub games: usize,
    pub lists: Vec<String>,
    /// The games of the line, for its check.
    pub paths: Vec<std::path::PathBuf>,
}

/// What the person pressed on a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::gui_v2) enum WhyAction {
    /// One of the catalogue routes (get or open a system's list).
    Route(RouteAction),
    /// Check exactly these games (again, when an earlier check found nothing).
    Check(Vec<std::path::PathBuf>),
    /// Use this installed list for the system (the person's choice, which
    /// DAT Catalogues can take back), then check the system's games.
    UseList { platform: String, list: String },
    /// Open Clean Up for the records whose file is gone from their place.
    CleanUp,
    /// Open Game folders: scan one, switch one on, or see which is away.
    Folders,
    /// Tidy the names they have instead (title only: nothing is looked up,
    /// nothing is marked verified).
    Tidy,
}

fn cause_of(state: CheckState) -> Option<Cause> {
    Some(match state {
        CheckState::NotCheckedYet => Cause::NotChecked,
        CheckState::ReadWhenAsked => Cause::OnNetwork,
        CheckState::CheckedBefore => Cause::CheckedBefore,
        CheckState::CatalogueNotInstalled => Cause::NoCatalogue,
        CheckState::CatalogueInstalledButUnassigned => Cause::ListNotChosen,
        CheckState::FormatNotSupported => Cause::KindNotListed,
        CheckState::AbsentFromCatalogues => Cause::NotInLists,
        CheckState::Inconclusive => Cause::Unsettled,
        CheckState::Verified | CheckState::FileMissingFromDisk | CheckState::StorageUnavailable => {
            return None;
        }
    })
}

/// Pure: the lines for the rows on the page that are not ready, never
/// counting a left-out row or a record whose file is gone from its place.
pub(super) fn lines(state: &RuleState) -> Vec<Line> {
    let mut grouped: BTreeMap<(String, Cause), Line> = BTreeMap::new();
    for row in &state.rows {
        if row.preview.is_ok()
            || state.excluded.contains(&row.source)
            || state.gone.contains(&row.source)
        {
            continue;
        }
        let Some(cause) = catalogue_route::state_of(state, row).and_then(cause_of) else {
            continue;
        };
        // The pill of a changed file is its own, and so is its line.
        let cause = match super::not_ready(state, row) {
            Some(super::NotReady::VerificationRequired) => Cause::FileChanged,
            _ => cause,
        };
        let platform = state.platform_of(&row.source).to_owned();
        let line = grouped
            .entry((platform.clone(), cause))
            .or_insert_with(|| Line {
                platform,
                cause,
                games: 0,
                lists: Vec::new(),
                paths: Vec::new(),
            });
        line.games += 1;
        line.paths.push(row.source.clone());
        if let Some(GameOutcome::InUnusedCatalogue(lists)) =
            state.check_games.outcome_of(&row.source)
        {
            for list in lists {
                if !line.lists.contains(list) {
                    line.lists.push(list.clone());
                }
            }
        }
    }
    grouped.into_values().collect()
}

fn games(n: usize) -> String {
    if n == 1 {
        "1 game".to_owned()
    } else {
        format!("{n} games")
    }
}

/// The plain-words sentence of a line.
pub(super) fn sentence(line: &Line) -> String {
    let system = archivefs_core::platform::display_name_for(&line.platform);
    let n = games(line.games);
    match line.cause {
        Cause::NotChecked => format!("{system}: {n} awaiting first check."),
        Cause::OnNetwork => {
            format!("{system}: {n} on network storage, not checked yet: read only when you ask.")
        }
        Cause::CheckedBefore => format!("{system}: {n} checked before, to be checked again."),
        Cause::FileChanged => {
            format!("{system}: {n} changed since the last check, to be checked again.")
        }
        Cause::NoCatalogue => {
            format!("{system}: no catalogue for it is in use yet, so {n} cannot be checked.")
        }
        Cause::ListNotChosen => match line.lists.as_slice() {
            [one] => format!(
                "{system}: {n} may be named by \u{201c}{one}\u{201d}, an installed list not used for this system yet."
            ),
            _ => format!(
                "{system}: {n} may be named by an installed list that is not used for this system yet."
            ),
        },
        Cause::KindNotListed => format!(
            "{system}: {n} are a kind of file the installed lists do not list, or list only in part."
        ),
        Cause::NotInLists => {
            format!("{system}: {n} checked, and the installed lists do not have them.")
        }
        Cause::Unsettled => {
            format!("{system}: {n} checked, and the lists could not settle which entry they are.")
        }
    }
}

/// The sentence for records whose file is gone from their place.
pub(super) fn gone_sentence(gone: usize) -> String {
    format!(
        "{} {} no longer at {} place (an older path or a moved folder). {} not counted above; Clean Up shows where they went.",
        if gone == 1 {
            "1 record's file".to_owned()
        } else {
            format!("{gone} records' files")
        },
        if gone == 1 { "is" } else { "are" },
        if gone == 1 { "its" } else { "their" },
        if gone == 1 { "It is" } else { "They are" },
    )
}

/// The panel. Shown only when nothing on the page is ready to rename.
pub(super) fn show(ui: &mut egui::Ui, state: &RuleState, busy: bool) -> Option<WhyAction> {
    if state.ready_count() > 0 {
        return None;
    }
    let name = format!(
        "why-not-ready:{}:{:?}",
        state.gone.len(),
        state.no_catalogue_for
    );
    let lines = state.memoised(name, || std::rc::Rc::new(lines(state)));
    // Never rows (a missing file cannot be renamed): counted from the scope.
    let gone = state.gone.len();
    if lines.is_empty() && gone == 0 {
        return None;
    }
    let mut action = None;
    ui.add_space(4.0);
    ui.label(egui::RichText::new("Why nothing is ready").strong());
    for line in lines.iter() {
        ui.push_id(("why-not-ready", &line.platform, line.cause), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(sentence(line));
                if let Some(asked) = button(ui, state, line, busy) {
                    action = Some(asked);
                }
            });
        });
    }
    if gone > 0 {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(gone_sentence(gone))
                    .size(page_kit::SMALL)
                    .color(crate::ui::theme::blue::SECONDARY_TEXT),
            );
            if page_kit::secondary_button(ui, "Open Clean Up").clicked() {
                action = Some(WhyAction::CleanUp);
            }
        });
    }
    action
}

fn button(ui: &mut egui::Ui, state: &RuleState, line: &Line, busy: bool) -> Option<WhyAction> {
    let platform = &line.platform;
    let check_label = if line.games == 1 {
        "Check this game".to_owned()
    } else {
        format!("Check these {} games", line.games)
    };
    match line.cause {
        Cause::NotChecked | Cause::OnNetwork | Cause::CheckedBefore | Cause::FileChanged => ui
            .add_enabled(!busy, egui::Button::new(check_label))
            .clicked()
            .then(|| WhyAction::Check(line.paths.clone())),
        Cause::NoCatalogue => {
            if state
                .getting
                .as_ref()
                .is_some_and(|(asked, _)| asked == platform)
            {
                ui.spinner();
                return None;
            }
            match state.needed_lists.get(platform) {
                Some(needed) if needed.automatic => ui
                    .add_enabled(
                        !busy && state.getting.is_none(),
                        egui::Button::new("Get it and check these games"),
                    )
                    .clicked()
                    .then(|| WhyAction::Route(RouteAction::Get(platform.clone()))),
                // The list's own box below has the provider's page and the
                // import; this line only points at the catalogue page.
                _ => page_kit::secondary_button(ui, "Open DAT Catalogues for it")
                    .clicked()
                    .then(|| WhyAction::Route(RouteAction::Open(platform.clone()))),
            }
        }
        Cause::ListNotChosen => match line.lists.as_slice() {
            [one] => ui
                .add_enabled(!busy, egui::Button::new("Use it and check these games"))
                .on_hover_text(
                    "Your choice: the list is used for this system from now on. DAT Catalogues can take it back.",
                )
                .clicked()
                .then(|| WhyAction::UseList {
                    platform: platform.clone(),
                    list: one.clone(),
                }),
            _ => page_kit::secondary_button(ui, "Choose a list in DAT Catalogues")
                .clicked()
                .then(|| WhyAction::Route(RouteAction::Open(platform.clone()))),
        },
        // Checked against the current lists, with an answer: another check
        // would say the same, so none is offered (owner 2027-01-01). Another
        // list can change it, and the games are checked again by themselves
        // when their lists change.
        Cause::KindNotListed | Cause::NotInLists | Cause::Unsettled => {
            ui.label(
                egui::RichText::new(super::ALREADY_CHECKED)
                    .size(page_kit::SMALL)
                    .color(crate::ui::theme::blue::SECONDARY_TEXT),
            );
            let mut asked = page_kit::secondary_button(ui, "Open DAT Catalogues")
                .clicked()
                .then(|| WhyAction::Route(RouteAction::Open(platform.clone())));
            // No exact check is possible for this kind of file: the names they
            // have can still be tidied, labelled as title only.
            if matches!(line.cause, Cause::KindNotListed | Cause::NotInLists)
                && page_kit::secondary_button(ui, "Tidy up names instead (title only)")
                    .on_hover_text(
                        "Spacing, underscores and stray marks only. Nothing is looked up and the games are not marked verified.",
                    )
                    .clicked()
            {
                asked = Some(WhyAction::Tidy);
            }
            asked
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use archivefs_core::dat::bulk_verify::{KIND_NOT_LISTED, NO_CATALOGUE};
    use archivefs_core::dat::rom_organisation::name_sources::{NO_VERIFIED_NAME, RuleRow};

    use super::super::RowFilter;
    use super::super::check_games::GameOutcome;
    use super::*;

    const PCE_CD: &str = "PC Engine CD";
    const NES: &str = "NES";

    fn row(path: &str) -> RuleRow {
        RuleRow {
            source: PathBuf::from(path),
            title: "Game".into(),
            current: "Game.chd".into(),
            proposed: None,
            agreed: None,
            candidates: Vec::new(),
            preview: Err(NO_VERIFIED_NAME.into()),
            refusal: None,
        }
    }

    /// PC Engine CD: two never checked, two whose system has no list at all,
    /// one an unused installed list names, one of a kind no list lists, one
    /// left out, and an old record whose file is gone. NES: one checked and
    /// absent from the lists.
    fn page() -> RuleState {
        let mut state = RuleState::default();
        for (path, platform) in [
            ("/g/new1.chd", PCE_CD),
            ("/g/new2.chd", PCE_CD),
            ("/g/none1.chd", PCE_CD),
            ("/g/none2.chd", PCE_CD),
            ("/g/extra.chd", PCE_CD),
            ("/g/kind.chd", PCE_CD),
            ("/g/left.chd", PCE_CD),
            ("/old/gone.chd", PCE_CD),
            ("/g/n.nes", NES),
        ] {
            state.rows.push(row(path));
            state.platforms.insert(PathBuf::from(path), platform.into());
        }
        let checks = &mut state.check_games;
        let none = GameOutcome::NeedsCatalogue(NO_CATALOGUE.into());
        checks.set_outcome("/g/none1.chd".into(), none.clone());
        checks.set_outcome("/g/none2.chd".into(), none);
        checks.set_outcome(
            "/g/extra.chd".into(),
            GameOutcome::InUnusedCatalogue(vec!["NEC - PC Engine CD (Extras)".into()]),
        );
        checks.set_outcome(
            "/g/kind.chd".into(),
            GameOutcome::NeedsCatalogue(KIND_NOT_LISTED.into()),
        );
        checks.set_outcome("/g/n.nes".into(), GameOutcome::NotInCatalogue);
        state.no_catalogue_for.insert(PCE_CD.into());
        state.excluded.insert(PathBuf::from("/g/left.chd"));
        state.gone.insert(PathBuf::from("/old/gone.chd"));
        state
    }

    /// A check that was stopped, or could not be saved, leaves a game that an
    /// older revision verified as it was: no line counts it as checked before.
    #[test]
    fn a_game_verified_by_an_older_revision_is_in_no_line_after_a_check_without_an_answer() {
        use archivefs_core::dat::rom_organisation::name_sources::{
            CHECKED_BEFORE, NAME_UNCHANGED, VERIFIED_BY_OLDER,
        };
        let mut state = RuleState::default();
        for (path, why) in [
            (
                "/g/other-name.nes",
                format!("{VERIFIED_BY_OLDER}, checked."),
            ),
            ("/g/named.nes", NAME_UNCHANGED.to_owned()),
            ("/g/not-verified.nes", format!("{CHECKED_BEFORE}: why.")),
        ] {
            let mut row = row(path);
            row.preview = Err(why);
            state.rows.push(row);
            state.platforms.insert(path.into(), NES.into());
            let outdated = GameOutcome::Outdated("an earlier revision".into());
            state.check_games.set_outcome(path.into(), outdated);
        }
        let lines = lines(&state);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].cause, Cause::CheckedBefore);
        assert_eq!(lines[0].paths, [PathBuf::from("/g/not-verified.nes")]);
    }

    /// A game that was checked and is in no list is counted apart from one
    /// still waiting for its check, in the line, the review list and the
    /// pills alike; neither is a decision for the person.
    #[test]
    fn a_checked_game_with_no_match_is_never_counted_as_not_checked_yet() {
        use super::super::{NotReady, not_ready};
        let state = page();
        let of = |path: &str| {
            let row = state
                .rows
                .iter()
                .find(|row| row.source == std::path::Path::new(path))
                .expect("row");
            not_ready(&state, row)
        };
        assert_eq!(of("/g/n.nes"), Some(NotReady::CheckedNoMatch));
        assert_eq!(of("/g/new1.chd"), Some(NotReady::AwaitingFirstCheck));
        assert_eq!(of("/g/none1.chd"), Some(NotReady::NoSuitableCatalogue));
        assert_eq!(of("/g/extra.chd"), Some(NotReady::NoSuitableCatalogue));
        assert_eq!(of("/g/kind.chd"), Some(NotReady::NoSuitableCatalogue));
        let count = |group| {
            state
                .rows
                .iter()
                .filter(|row| not_ready(&state, row) == Some(group))
                .count()
        };
        assert_eq!(count(NotReady::CheckedNoMatch), 1);
        assert_eq!(count(NotReady::NeedsDecision), 0);
        // Saved checks say the same without this window's check: in no list
        // or not settled is a no-match, lists that disagree are a decision.
        let mut saved = row("/g/saved.nes");
        saved.preview = Err(
            archivefs_core::dat::rom_organisation::name_sources::checked_not_listed("2026-12-26"),
        );
        assert_eq!(not_ready(&state, &saved), Some(NotReady::CheckedNoMatch));
        saved.preview = Err(
            archivefs_core::dat::rom_organisation::name_sources::checked_no_answer("2026-12-26"),
        );
        assert_eq!(not_ready(&state, &saved), Some(NotReady::CheckedNoMatch));
        saved.preview = Err(
            archivefs_core::dat::rom_organisation::name_sources::checked_needs_choice("2026-12-26"),
        );
        assert_eq!(not_ready(&state, &saved), Some(NotReady::NeedsDecision));
        // A decision is counted once: never also under "No catalogue match".
        assert!(!super::super::check_pill(
            &state,
            &saved,
            super::super::RowFilter::NoMatch
        ));
        // A file that changed since its check is neither.
        let mut changed = page();
        changed.check_games.set_outcome(
            "/g/n.nes".into(),
            GameOutcome::Outdated("the file changed".into()),
        );
        let outdated = changed
            .rows
            .iter()
            .find(|row| row.source.ends_with("n.nes"));
        assert_eq!(
            not_ready(&changed, outdated.expect("row")),
            Some(NotReady::VerificationRequired)
        );
        assert_eq!(NotReady::CheckedNoMatch.chip(), "Checked: no match");
        // An arcade set needs no catalogue check, and is never "not ready".
        let mut arcade = row("/g/arcade/set.zip");
        arcade.preview =
            Err(archivefs_core::dat::rom_organisation::name_sources::ARCADE_SET_NAMED_ROW.into());
        assert!(super::super::needs_no_catalogue_check(&arcade));
        assert_eq!(not_ready(&state, &arcade), None);
        // It is accounted for under its own name, is never sent through the
        // ordinary catalogue check, and the page says one sentence about it.
        assert!(super::super::arcade_set(&arcade));
        assert!(!super::super::arcade_set(&saved));
        assert!(
            super::super::check_games::unchecked_paths_whenever(
                std::slice::from_ref(&arcade),
                &Default::default(),
                &state.check_games,
            )
            .is_empty()
        );
        assert_eq!(
            super::super::slow_game_words(
                std::path::Path::new("/g/Pitfall.a26"),
                std::time::Duration::from_secs(7)
            )
            .split(':')
            .next(),
            Some("Still on \u{201c}Pitfall.a26\u{201d} (7 s)")
        );
        assert_eq!(super::super::arcade_sets_words(0, 0, 0, None), None);
        let words = super::super::arcade_sets_words(12_345, 0, 0, None).expect("words");
        assert!(words.starts_with("These 12345 arcade sets keep their file names"));
        assert!(words.ends_with("nothing needs renaming on disk."));
        assert!(
            super::super::arcade_sets_words(2, 1, 0, None)
                .expect("words")
                .ends_with("1 display title can be improved without touching the file.")
        );
        // Nothing to improve because it is done, or because no list says
        // more: the page says which.
        let done = super::super::arcade_sets_words(3, 0, 3, Some("no list.")).expect("words");
        assert!(done.ends_with("3 already show their full title."), "{done}");
        let none = super::super::arcade_sets_words(3, 0, 0, Some("no list.")).expect("words");
        assert!(
            none.ends_with("No full titles can be shown: no list."),
            "{none}"
        );
        assert!(!super::super::needs_no_catalogue_check(&saved));
        // A game on read-only storage cannot be renamed here: never a decision.
        let mut read_only = row("/g/ro.nes");
        read_only.preview = Err(super::super::titles::READ_ONLY_SOURCE.into());
        assert_eq!(
            not_ready(&state, &read_only),
            Some(NotReady::CannotRenameHere)
        );
    }

    #[test]
    fn each_system_and_cause_is_one_line_with_its_count() {
        let lines = lines(&page());
        let got: Vec<(&str, Cause, usize)> = lines
            .iter()
            .map(|line| (line.platform.as_str(), line.cause, line.games))
            .collect();
        assert_eq!(
            got,
            vec![
                (NES, Cause::NotInLists, 1),
                (PCE_CD, Cause::NotChecked, 2),
                (PCE_CD, Cause::NoCatalogue, 2),
                (PCE_CD, Cause::ListNotChosen, 1),
                (PCE_CD, Cause::KindNotListed, 1),
            ],
            "a left-out game and a record whose file is gone are never counted"
        );
        let extra = lines
            .iter()
            .find(|line| line.cause == Cause::ListNotChosen)
            .unwrap();
        assert_eq!(extra.lists, vec!["NEC - PC Engine CD (Extras)".to_string()]);
        let not_checked = lines
            .iter()
            .find(|line| line.cause == Cause::NotChecked)
            .unwrap();
        assert_eq!(
            not_checked.paths,
            vec![PathBuf::from("/g/new1.chd"), PathBuf::from("/g/new2.chd")],
            "the line's check is exactly its games"
        );
        assert!(sentence(extra).contains("\u{201c}NEC - PC Engine CD (Extras)\u{201d}"));
    }

    #[test]
    fn the_pills_count_no_match_and_not_checked_and_never_a_missing_record() {
        let mut state = page();
        // As on the page: a missing file is never a row (split_gone).
        state.rows.retain(|row| !state.gone.contains(&row.source));
        let pill = |filter| {
            state
                .rows
                .iter()
                .filter(|row| super::super::check_pill(&state, row, filter))
                .map(|row| row.source.display().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(pill(RowFilter::NoMatch), ["/g/n.nes"]);
        assert_eq!(
            pill(RowFilter::NotChecked),
            ["/g/new1.chd", "/g/new2.chd", "/g/left.chd"]
        );
    }

    /// A game the collection's count found out of reach is not "awaiting first
    /// check": it has a pill of its own, no check is offered for it, and a
    /// check that did read it since then speaks for it.
    #[test]
    fn a_game_out_of_reach_has_its_own_pill_on_rename_by_rule() {
        use super::super::view::count_for_tests as count;
        let mut state = page();
        state.rows.retain(|row| !state.gone.contains(&row.source));
        let waiting = count(&state, RowFilter::NotChecked);
        let all = count(&state, RowFilter::All);
        let before = state.times_made_again();
        state.set_out_of_reach([PathBuf::from("/g/new1.chd")].into());
        assert_eq!(state.times_made_again(), before + 1);
        state.set_out_of_reach([PathBuf::from("/g/new1.chd")].into());
        assert_eq!(state.times_made_again(), before + 1, "nothing changed");
        assert_eq!(count(&state, RowFilter::OutOfReach), 1);
        // While the collection is counted again, the page says so.
        assert_eq!(state.counts_line(), None);
        state.counting_again = true;
        assert!(
            state
                .counts_line()
                .is_some_and(|line| line.contains("counted again"))
        );
        assert_eq!(count(&state, RowFilter::NotChecked), waiting - 1);
        let parts = |state: &RuleState| {
            RowFilter::PARTS
                .iter()
                .map(|part| count(state, *part))
                .sum::<usize>()
        };
        assert_eq!(parts(&state), all);
        assert!(!super::super::check_again_paths(&state).contains(&PathBuf::from("/g/new1.chd")));
        state
            .check_games
            .set_outcome("/g/new1.chd".into(), GameOutcome::NotInCatalogue);
        assert_eq!(count(&state, RowFilter::OutOfReach), 0);
        assert_eq!(parts(&state), all);
    }

    /// Games no background check gets to are not "awaiting first check": one on
    /// network storage has its own pill and a check to ask for, one of a kind
    /// no list covers needs another list. An answer since then goes first.
    #[test]
    fn games_left_out_by_rule_never_await_their_first_check() {
        use super::super::view::count_for_tests as count;
        let mut state = page();
        state.rows.retain(|row| !state.gone.contains(&row.source));
        let (waiting, all) = (
            count(&state, RowFilter::NotChecked),
            count(&state, RowFilter::All),
        );
        let (network, kind) = (PathBuf::from("/g/new1.chd"), PathBuf::from("/g/new2.chd"));
        state.set_left_out_by_rule(
            [
                (network.clone(), CheckState::ReadWhenAsked),
                (kind.clone(), CheckState::FormatNotSupported),
            ]
            .into(),
        );
        assert_eq!(count(&state, RowFilter::NotChecked), waiting - 2);
        assert_eq!(count(&state, RowFilter::OnNetwork), 1);
        let parts: usize = RowFilter::PARTS
            .iter()
            .map(|part| count(&state, *part))
            .sum();
        assert_eq!(parts, all);
        let found = lines(&state);
        let line = |cause| found.iter().find(|line| line.cause == cause).unwrap();
        assert_eq!(line(Cause::OnNetwork).paths, [network.clone()]);
        assert!(sentence(line(Cause::OnNetwork)).contains("read only when you ask"));
        assert!(line(Cause::KindNotListed).paths.contains(&kind));
        state
            .check_games
            .set_outcome(network, GameOutcome::NotInCatalogue);
        assert_eq!(count(&state, RowFilter::OnNetwork), 0);
    }

    /// A game read before and one never read, side by side: two groups, two
    /// pills and two lines, both offered their check (owner 2027-01-02).
    #[test]
    fn a_game_checked_before_is_never_counted_as_awaiting_its_first_check() {
        use super::super::view::count_for_tests as count;
        use super::super::{NotReady, check_games, not_ready};
        use archivefs_core::dat::rom_organisation::name_sources::CHECKED_BEFORE;
        let mut state = RuleState::default();
        for (path, why) in [
            ("/g/never.d88", NO_VERIFIED_NAME.to_string()),
            (
                "/g/was-verified.d88",
                format!(
                    "{CHECKED_BEFORE}: the catalogues have changed since. Last answer: verified by A list, 2012 (checked 2027-01-01)."
                ),
            ),
            (
                "/g/was-in-none.d88",
                format!(
                    "{CHECKED_BEFORE}: the catalogues have changed since. Last answer: none of the lists had it (checked 2026-12-26)."
                ),
            ),
            (
                "/g/changed.d88",
                format!(
                    "{CHECKED_BEFORE}: the file has changed since. Last answer: verified by A list, 2012 (checked 2027-01-01)."
                ),
            ),
        ] {
            let mut one = row(path);
            one.preview = Err(why);
            state.platforms.insert(one.source.clone(), NES.into());
            state.rows.push(one);
        }
        let groups: Vec<_> = state
            .rows
            .iter()
            .map(|row| not_ready(&state, row))
            .collect();
        assert_eq!(
            groups,
            [
                Some(NotReady::AwaitingFirstCheck),
                Some(NotReady::CheckedBefore),
                Some(NotReady::CheckedBefore),
                Some(NotReady::VerificationRequired),
            ]
        );
        assert_eq!(count(&state, RowFilter::NotChecked), 1);
        assert_eq!(count(&state, RowFilter::CheckedBefore), 2);
        assert_eq!(count(&state, RowFilter::FileChanged), 1);
        assert_eq!(count(&state, RowFilter::Review), 0);
        let parts: usize = RowFilter::PARTS
            .iter()
            .map(|part| count(&state, *part))
            .sum();
        assert_eq!(parts, count(&state, RowFilter::All));
        let lines: Vec<_> = lines(&state)
            .iter()
            .map(|line| (line.cause, line.games))
            .collect();
        assert_eq!(
            lines,
            [
                (Cause::NotChecked, 1),
                (Cause::CheckedBefore, 2),
                (Cause::FileChanged, 1),
            ]
        );
        // One check takes them all.
        let asked =
            check_games::unchecked_paths_whenever(&state.rows, &state.excluded, &state.check_games);
        assert_eq!(asked.len(), 4);
    }

    /// Every game is under exactly one pill, so the pills add up to All.
    #[test]
    fn every_game_is_counted_under_exactly_one_pill() {
        let mut state = page();
        state.rows.retain(|row| !state.gone.contains(&row.source));
        let mut arcade = row("/g/arcade/pacman.zip");
        arcade.preview =
            Err(archivefs_core::dat::rom_organisation::name_sources::ARCADE_SET_NAMED_ROW.into());
        let mut read_only = row("/g/ro.nes");
        read_only.preview = Err(super::super::titles::READ_ONLY_SOURCE.into());
        let mut other = row("/g/odd.nes");
        other.preview = Err("A reason of its own".into());
        state.rows.extend([arcade, read_only, other]);
        let all = super::super::view::count_for_tests(&state, RowFilter::All);
        let parts: Vec<(RowFilter, usize)> = RowFilter::PARTS
            .iter()
            .map(|part| (*part, super::super::view::count_for_tests(&state, *part)))
            .collect();
        assert_eq!(
            parts.iter().map(|(_, games)| games).sum::<usize>(),
            all,
            "{parts:?}"
        );
        let games = |part| parts.iter().find(|(p, _)| *p == part).map(|(_, n)| *n);
        assert_eq!(games(RowFilter::ArcadeSet), Some(1));
        assert_eq!(games(RowFilter::ReadOnlyHere), Some(1));
        assert!(games(RowFilter::NotChecked) >= Some(1) && games(RowFilter::NoMatch) >= Some(1));
    }

    /// Check Again takes the games a check can still help, never one already
    /// settled against the current lists.
    #[test]
    fn check_again_leaves_out_games_settled_against_the_current_lists() {
        use super::super::{NotReady, not_ready};
        let mut state = page();
        state.rows.retain(|row| !state.gone.contains(&row.source));
        let mut unsettled = row("/g/unsettled.chd");
        unsettled.preview = Err(format!(
            "{} (two entries fit)",
            archivefs_core::dat::rom_organisation::name_sources::CHECKED_NO_ANSWER
        ));
        state.rows.push(unsettled);
        state
            .platforms
            .insert(PathBuf::from("/g/unsettled.chd"), PCE_CD.into());
        let again = super::super::check_again_paths(&state);
        // A game never checked is not checked "again" (owner 2027-01-01, from
        // the installed r14: "Check again (2144)" beside 2,144 never checked):
        // it is under "Awaiting first check" only.
        assert!(!again.contains(&PathBuf::from("/g/new1.chd")));
        for row in &state.rows {
            if not_ready(&state, row) == Some(NotReady::AwaitingFirstCheck) {
                assert!(!again.contains(&row.source), "{}", row.source.display());
            }
        }
        assert_eq!(
            sentence(&Line {
                platform: PCE_CD.into(),
                cause: Cause::NotChecked,
                games: 2,
                lists: Vec::new(),
                paths: Vec::new(),
            })
            .split(": ")
            .nth(1),
            Some("2 games awaiting first check.")
        );
        for settled in ["/g/unsettled.chd", "/g/kind.chd", "/g/n.nes"] {
            assert!(!again.contains(&PathBuf::from(settled)), "{settled}");
        }
        assert!(
            !again.contains(&PathBuf::from("/g/left.chd")),
            "left out stays out"
        );
        state.system = "NES".into();
        assert!(super::super::check_again_paths(&state).is_empty());
        assert!(super::super::ALREADY_CHECKED.contains("add or update a list"));
    }

    #[test]
    fn the_old_records_line_says_they_are_not_counted() {
        assert_eq!(
            gone_sentence(115),
            "115 records' files are no longer at their place (an older path or a moved folder). They are not counted above; Clean Up shows where they went."
        );
        assert!(gone_sentence(1).starts_with("1 record's file is no longer at its place"));
    }
}
