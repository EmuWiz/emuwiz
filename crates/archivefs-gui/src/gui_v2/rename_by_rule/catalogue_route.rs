//! The way from Rename Games to the list a system's games need, and back.
//!
//! What each game's check found is read as [`CheckState`], the states every
//! identification page uses. When games of a system are still not verified
//! after a check against what is installed (the installed lists do not list
//! them, or match them only in part), or no list for the system is installed
//! at all, the page names the list that would help and says why, then offers
//! what its provider allows: EmuWiz gets it itself where the terms permit (the
//! existing libretro-database download), otherwise the provider's own download
//! page and the existing import of the file the person downloaded. Redump
//! lists come through the libretro mirror only; redump.org is never fetched. An installed list that cannot be used is named,
//! with the import beside it. The page's games and choices stay as they are
//! meanwhile; what is installed is read again on the way back, and the check
//! is offered again only for a system whose list has arrived since.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use archivefs_core::dat::bulk_verify::{KIND_NOT_LISTED, NO_CATALOGUE};
use archivefs_core::dat::catalogue_support::{
    CatalogueSupport, NeededCatalogue, arcade_machine, needed_catalogue, platform_catalogue_support,
};
use archivefs_core::dat::game_check::{CatalogueSupply, CheckState, NextStep};
use archivefs_core::dat::model::DatEcosystem;
use archivefs_core::dat::rom_organisation::name_sources::{
    CHECKED_NO_ANSWER, NAME_UNCHANGED, NO_VERIFIED_NAME, RuleRow, is_checked_before,
    is_verified_by_older,
};
use archivefs_core::identity_attention::ReferenceInventory;
use eframe::egui;

use super::RuleState;
use super::check_games::GameOutcome;
use crate::dat_catalogue_picker::Unusable;
use crate::ui::page_kit;

/// What the person asked for in one system's box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::gui_v2) enum RouteAction {
    /// EmuWiz downloads the system's list (where its provider allows that).
    Get(String),
    /// The file the person downloaded, for this system.
    Import(String, PathBuf),
    /// Check this system's games again: its list has arrived.
    Recheck(String),
    /// Open DAT Catalogues on this system (a list only that page gets).
    Open(String),
}

/// What is installed, for these systems.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Needs {
    /// No list at all is installed.
    pub none_for: BTreeSet<String>,
    /// EmuWiz knows no catalogue at all: never sent to look for one.
    pub unknown: BTreeSet<String>,
    /// The main list each one still needs.
    pub needed: BTreeMap<String, NeededCatalogue>,
    /// Installed lists of the system that cannot be used.
    pub unusable: BTreeMap<String, Vec<Unusable>>,
}

/// Pure: what `inventory` and the unusable lists say about `platforms`.
pub(super) fn needs_from<'a>(
    inventory: &ReferenceInventory,
    unusable: &[Unusable],
    platforms: impl Iterator<Item = &'a String>,
) -> Needs {
    let failed = BTreeSet::new();
    let mut needs = Needs::default();
    for platform in platforms {
        if platform.is_empty() || platform.as_str() == crate::gui_v2::library::UNKNOWN_PLATFORM {
            continue;
        }
        let needed = needed_catalogue(platform, inventory);
        // An arcade machine system is checked against the arcade catalogue:
        // it is never one "no catalogue is known" for.
        match platform_catalogue_support(platform, inventory, &failed).state {
            CatalogueSupport::InstalledWorking => {}
            _ if arcade_machine(platform).is_some() => {
                if needed.is_some() {
                    needs.none_for.insert(platform.clone());
                }
            }
            CatalogueSupport::NoKnownCatalogue => {
                needs.unknown.insert(platform.clone());
            }
            _ => {
                needs.none_for.insert(platform.clone());
            }
        }
        if let Some(needed) = needed {
            needs.needed.insert(platform.clone(), needed);
        }
        let canonical = archivefs_core::canonical_platform_for_alias(platform).unwrap_or(platform);
        let broken: Vec<Unusable> = unusable
            .iter()
            .filter(|list| list.platform.eq_ignore_ascii_case(canonical))
            .cloned()
            .collect();
        if !broken.is_empty() {
            needs.unusable.insert(platform.clone(), broken);
        }
    }
    needs
}

/// Reads the person's installed catalogues (the same read Rename Games
/// always made when its preview is built). Nothing is claimed when they
/// cannot be read.
pub(super) fn read_needs<'a>(platforms: impl Iterator<Item = &'a String>) -> Needs {
    match crate::dat_catalogue_picker::catalogue_inventory() {
        Some((inventory, unusable)) => needs_from(&inventory, &unusable, platforms),
        None => Needs::default(),
    }
}

/// One game's state, in the words every identification page uses. `None` for
/// a game that is named.
pub(super) fn state_of(state: &RuleState, row: &RuleRow) -> Option<CheckState> {
    // ScummVM identifies its own games; no catalogue check applies.
    if super::titles::scummvm_reason(&row.source).is_some() {
        return None;
    }
    let platform = state.platform_of(&row.source);
    let supply = if state.no_catalogue_for.contains(platform) {
        CatalogueSupply::NoneInstalled
    } else {
        CatalogueSupply::InstalledUnassigned
    };
    let why = row.preview.as_ref().err();
    Some(match state.check_games.outcome_of(&row.source) {
        // Verified by an older revision, also when it already has its name: a
        // check that came to no answer takes nothing away.
        Some(GameOutcome::Waiting(_) | GameOutcome::Outdated(_))
            if why.is_some_and(|why| why == NAME_UNCHANGED || is_verified_by_older(why)) =>
        {
            CheckState::Verified
        }
        // The one count's answer for the whole program. A check made here
        // since then did read the file, so its own answer goes first.
        None if state.out_of_reach.contains(&row.source) => CheckState::StorageUnavailable,
        None | Some(GameOutcome::Waiting(_) | GameOutcome::Outdated(_))
            if row
                .preview
                .as_ref()
                .err()
                .is_some_and(|why| is_checked_before(why)) =>
        {
            CheckState::CheckedBefore
        }
        None if row
            .preview
            .as_ref()
            .err()
            .is_some_and(|why| why == NO_VERIFIED_NAME) =>
        {
            state
                .left_out_by_rule
                .get(&row.source)
                .copied()
                .unwrap_or(CheckState::NotCheckedYet)
        }
        // Checked before (the saved check says so) and no installed list has
        // it: another list can change that, another check cannot.
        None if row.preview.as_ref().err().is_some_and(|why| {
            archivefs_core::dat::rom_organisation::name_sources::is_checked_not_listed(why)
        }) =>
        {
            CheckState::AbsentFromCatalogues
        }
        // Checked before (the saved check says so) and no catalogue could
        // settle it: an answer, not a game waiting for a check.
        None if row
            .preview
            .as_ref()
            .err()
            .is_some_and(|why| why.starts_with(CHECKED_NO_ANSWER)) =>
        {
            CheckState::Inconclusive
        }
        None => return None,
        Some(GameOutcome::NeedsCatalogue(why)) if why == KIND_NOT_LISTED => {
            CheckState::FormatNotSupported
        }
        Some(GameOutcome::NeedsCatalogue(why)) if why == NO_CATALOGUE => match supply {
            CatalogueSupply::NoneInstalled => CheckState::CatalogueNotInstalled,
            CatalogueSupply::InstalledUnassigned => CheckState::CatalogueInstalledButUnassigned,
        },
        // Its list is installed but cannot be used: as good as not there.
        Some(GameOutcome::NeedsCatalogue(_)) => CheckState::CatalogueNotInstalled,
        Some(GameOutcome::KindNotListed) => CheckState::FormatNotSupported,
        Some(GameOutcome::NotProvenByLists) => CheckState::AbsentFromCatalogues,
        Some(GameOutcome::NotInCatalogue) => CheckState::AbsentFromCatalogues,
        Some(GameOutcome::FitsSeveral) => CheckState::Inconclusive,
        Some(GameOutcome::InUnusedCatalogue(_)) => CheckState::CatalogueInstalledButUnassigned,
        Some(GameOutcome::Outdated(_)) => CheckState::CheckedBefore,
        Some(GameOutcome::Waiting(_)) => CheckState::NotCheckedYet,
    })
}

/// Whether another list of the game's system can change this state: never for
/// a game that was not checked against what is installed, unless nothing is.
fn another_list_helps(state: CheckState, none_installed: bool) -> bool {
    match state.next_step() {
        NextStep::GetCatalogue | NextStep::AddCatalogueForFormat | NextStep::NameItYourself => true,
        NextStep::CheckNow => none_installed,
        _ => false,
    }
}

/// The games of `platform` on the page that another list of it may name: the
/// check against what is installed left them unverified (no installed list
/// lists them or their kind of file, or one matched them only in part), or
/// nothing is installed for the system at all.
pub(super) fn waiting_for_list(state: &RuleState, platform: &str) -> Vec<PathBuf> {
    let none_installed =
        state.no_catalogue_for.contains(platform) || state.lists_arrived.contains_key(platform);
    state
        .rows
        .iter()
        .filter(|row| !state.excluded.contains(&row.source))
        .filter(|row| state.platform_of(&row.source) == platform)
        .filter(|row| {
            state_of(state, row).is_some_and(|check| another_list_helps(check, none_installed))
        })
        .map(|row| row.source.clone())
        .collect()
}

/// How many games of one system the page still says something about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Waiting {
    /// As [`waiting_for_list`] names them.
    for_list: usize,
    /// As [`waiting_without_known_list`] counts them.
    without_known_list: usize,
    /// Still without a name, for whatever reason.
    unnamed: usize,
}

/// Every system's counts from one look through the games, kept while nothing
/// they are made from changed: the page asks for each system, several times a
/// frame, and a look per system made every frame take over a second on a
/// library of 142,664 games. Counts only: what a button acts on is read fresh.
fn waiting_by_system(state: &RuleState) -> Rc<BTreeMap<String, Waiting>> {
    let name = format!(
        "waiting-by-system:{:?}:{:?}",
        state.no_catalogue_for,
        state.lists_arrived.keys()
    );
    state.memoised(name, || {
        let mut systems: BTreeMap<&str, Waiting> = BTreeMap::new();
        for row in &state.rows {
            if state.excluded.contains(&row.source) {
                continue;
            }
            let platform = state.platform_of(&row.source);
            let check = state_of(state, row);
            let without_list = no_list_could_say(state, row);
            if check.is_none() && !without_list {
                continue;
            }
            let none_installed = state.no_catalogue_for.contains(platform)
                || state.lists_arrived.contains_key(platform);
            let waiting = systems.entry(platform).or_default();
            waiting.unnamed += usize::from(check.is_some());
            waiting.for_list +=
                usize::from(check.is_some_and(|check| another_list_helps(check, none_installed)));
            waiting.without_known_list += usize::from(without_list);
        }
        Rc::new(
            systems
                .into_iter()
                .map(|(platform, waiting)| (platform.to_owned(), waiting))
                .collect(),
        )
    })
}

fn waiting(state: &RuleState, platform: &str) -> Waiting {
    waiting_by_system(state)
        .get(platform)
        .copied()
        .unwrap_or_default()
}

/// After the person was away at the catalogues: what is installed now. A
/// system whose list has arrived since is offered its check again.
pub(super) fn take_new_needs(state: &mut RuleState, now: Needs) {
    let before_needed = std::mem::take(&mut state.needed_lists);
    let before_none = std::mem::take(&mut state.no_catalogue_for);
    for (platform, needed) in before_needed {
        if !now.needed.contains_key(&platform) {
            state.lists_arrived.insert(platform, needed.name);
        }
    }
    for platform in before_none {
        if !now.none_for.contains(&platform) && !state.lists_arrived.contains_key(&platform) {
            let name = format!(
                "a catalogue for {}",
                archivefs_core::platform::display_name_for(&platform)
            );
            state.lists_arrived.insert(platform, name);
        }
    }
    state.no_catalogue_for = now.none_for;
    state.no_list_known = now.unknown;
    state.needed_lists = now.needed;
    state.unusable_lists = now.unusable;
}

fn games(n: usize) -> String {
    if n == 1 {
        "1 game".into()
    } else {
        format!("{n} games")
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The sentence that names the list and says why. `waiting` games of the
/// system wait for it; `none_installed`: no list of the system is there.
pub(super) fn needed_sentence(
    needed: &NeededCatalogue,
    waiting: usize,
    none_installed: bool,
) -> String {
    let display = archivefs_core::platform::display_name_for(&needed.platform);
    let name = capitalised(&needed.name);
    if none_installed {
        return format!(
            "{display}: no catalogue for it is installed, so {} cannot be checked yet. {name} is the one to get. {}",
            games(waiting),
            needed.why
        );
    }
    let (are, them) = if waiting == 1 {
        ("is", "it")
    } else {
        ("are", "them")
    };
    let reason = match needed.ecosystem {
        DatEcosystem::Redump => {
            format!("{name} lists many more {display} discs, with every track of each.")
        }
        _ => format!("{name} may name {them}. {}", needed.why),
    };
    format!(
        "{display}: {} {are} still not verified: the lists you have do not list {them}, or match {them} only in part. {reason}",
        games(waiting)
    )
}

/// How to get a list EmuWiz may not download itself.
pub(super) fn by_hand_sentence(needed: &NeededCatalogue) -> String {
    let display = archivefs_core::platform::display_name_for(&needed.platform);
    let provider = needed.ecosystem.label();
    format!(
        "{provider} does not let programs download its lists, so get it in your browser: open {provider}\u{2019}s download page and download the {display} list. Then choose the file you downloaded here (the ZIP is fine). EmuWiz finds its system by itself."
    )
}

/// One line for an installed list of the system that cannot be used.
pub(super) fn unusable_sentence(platform: &str, list: &Unusable) -> String {
    let display = archivefs_core::platform::display_name_for(platform);
    format!(
        "\u{201c}{}\u{201d}, your {display} list, was not used: {}. Import it again to use it.",
        list.name, list.what
    )
}

pub(super) const GET_TERMS: &str = "EmuWiz downloads it from libretro-database (CC-BY-SA-4.0), adds it to your catalogues and checks these games. Only the games are read; none is changed. You can take the list out again under DAT Catalogues.";

pub(super) const CHOICES_KEPT: &str = "Your choices on this page are kept while you do this.";

/// Said for a system no catalogue is known for: there is nothing to look for.
pub(super) fn no_list_known_sentence(platform: &str, waiting: usize) -> String {
    let display = archivefs_core::platform::display_name_for(platform);
    format!(
        "{display}: EmuWiz knows no catalogue that lists these games, so {} cannot be named from one. There is no list to look for; you can tidy the names instead.",
        if waiting == 1 { "this one" } else { "they" }
    )
}

/// The games of a system no catalogue is known for that a check could not
/// name for want of one.
pub(super) fn waiting_without_known_list(state: &RuleState, platform: &str) -> usize {
    waiting(state, platform).without_known_list
}

/// A check could not name this game for want of a list that covers it.
fn no_list_could_say(state: &RuleState, row: &RuleRow) -> bool {
    matches!(
        state.check_games.outcome_of(&row.source),
        Some(
            GameOutcome::NeedsCatalogue(_)
                | GameOutcome::KindNotListed
                | GameOutcome::NotProvenByLists
        )
    )
}

/// Whether any game of `platform` on the page is still without its name.
fn has_unnamed(state: &RuleState, platform: &str) -> bool {
    waiting(state, platform).unnamed > 0
}

/// The import button and its picker. Some(path) once a file is chosen.
fn import_button(ui: &mut egui::Ui, busy: bool, primary: bool) -> Option<PathBuf> {
    let label = "Import the file you downloaded\u{2026}";
    let pressed = if primary {
        page_kit::primary_button(ui, label).clicked()
    } else {
        page_kit::secondary_button(ui, label).clicked()
    };
    crate::ui::picker::Dialog::new()
        .of("rename-import-catalogue")
        .set_title("Choose the catalogue you downloaded (ZIP or DAT)")
        .add_filter("Catalogues", &["zip", "dat", "xml"])
        .pick_file_if(ui.ctx(), pressed && !busy)
}

/// One box per system whose list is missing or broken, and a line for each
/// whose list has arrived. Returns what was pressed.
pub(super) fn show(ui: &mut egui::Ui, state: &RuleState, busy: bool) -> Option<RouteAction> {
    let mut action = None;
    for platform in &state.no_list_known {
        let waiting = waiting_without_known_list(state, platform);
        if waiting > 0 {
            ui.label(no_list_known_sentence(platform, waiting));
        }
    }
    for (platform, lists) in &state.unusable_lists {
        if !has_unnamed(state, platform) {
            continue;
        }
        for list in lists {
            ui.push_id(("list-unusable", platform, &list.name), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(unusable_sentence(platform, list));
                    if let Some(path) = import_button(ui, busy, false) {
                        action = Some(RouteAction::Import(platform.clone(), path));
                    }
                });
            });
        }
    }
    for (platform, name) in &state.lists_arrived {
        let waiting = waiting(state, platform).for_list;
        if waiting == 0 {
            continue;
        }
        ui.push_id(("list-arrived", platform), |ui| {
            ui.label(format!("{} is in your catalogues now.", capitalised(name)));
            let label = if waiting == 1 {
                "Check this game again".to_owned()
            } else {
                format!("Check these {waiting} games again")
            };
            if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                action = Some(RouteAction::Recheck(platform.clone()));
            }
        });
    }
    for (platform, needed) in &state.needed_lists {
        // A list has just arrived: its recheck comes first. What is still
        // missing is only known once the games were checked against it.
        if state.lists_arrived.contains_key(platform) {
            continue;
        }
        let waiting = waiting(state, platform).for_list;
        if waiting == 0 {
            continue;
        }
        let none_installed = state.no_catalogue_for.contains(platform);
        let getting = state
            .getting
            .as_ref()
            .is_some_and(|(asked, _)| asked == platform);
        ui.push_id(("list-needed", platform), |ui| {
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(needed_sentence(needed, waiting, none_installed)).strong(),
            );
            if getting {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Getting {}\u{2026}", needed.name));
                });
                return;
            }
            let by_hand = !needed.automatic && needed.source_link.is_some();
            ui.horizontal_wrapped(|ui| {
                if needed.automatic {
                    if ui
                        .add_enabled(
                            !busy && state.getting.is_none(),
                            egui::Button::new("Get it and check these games"),
                        )
                        .clicked()
                    {
                        action = Some(RouteAction::Get(platform.clone()));
                    }
                } else if let Some(link) = needed.source_link {
                    let page = format!("Open {}\u{2019}s download page", needed.ecosystem.label());
                    if page_kit::secondary_button(ui, &page).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(link));
                    }
                } else {
                    // A list only the catalogue page gets (the arcade one).
                    let display = archivefs_core::platform::display_name_for(platform);
                    let open = format!("Open DAT Catalogues for {display}");
                    if page_kit::secondary_button(ui, &open).clicked() {
                        action = Some(RouteAction::Open(platform.clone()));
                    }
                }
                if let Some(path) = import_button(ui, busy, by_hand) {
                    action = Some(RouteAction::Import(platform.clone(), path));
                }
            });
            let tail = if needed.automatic {
                GET_TERMS.to_owned()
            } else if by_hand {
                by_hand_sentence(needed)
            } else {
                needed.why.clone()
            };
            ui.label(egui::RichText::new(format!("{tail} {CHOICES_KEPT}")).size(page_kit::SMALL));
        });
    }
    action
}

/// The systems that have a box of their own: the general "Open DAT
/// Catalogues" line is not repeated for them.
pub(super) fn has_box(state: &RuleState, platform: &str) -> bool {
    state.no_list_known.contains(platform)
        || (state.needed_lists.contains_key(platform)
            && !state.lists_arrived.contains_key(platform)
            && waiting(state, platform).for_list > 0)
}

#[cfg(test)]
mod tests;
