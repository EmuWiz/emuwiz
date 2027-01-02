//! One game across systems, inside One per Game: grouped rows, the Systems
//! part of a game's panel, and the review of suggested groups.
//!
//! The grouping is core's (`archivefs_core::editions::systems`). Nothing here
//! is identity: a group only decides which system's row is shown first and
//! keeps the others one click away. It is off until the person turns it on.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::channel;

use archivefs_core::editions::EditionIndex;
use archivefs_core::editions::preferences::Saved;
use archivefs_core::editions::systems::{
    self, Entry, Group, MemberRef, NewGroup, RommFile, Suggestion, SystemFile, SystemsView, Tier,
};
use archivefs_core::identity_source::cache::{IdentityCacheLocation, load_cache};
use archivefs_core::identity_source::model::IdentityProvider;
use archivefs_core::platform::display_name_for as name_of;
use eframe::egui::{self, RichText};

use super::super::browse_play::thousands;
use super::super::library::{Game, Library, UNKNOWN_PLATFORM};
use super::super::{App, Route};
use super::{Job, Outcome, SavedResult, Sources, State, count};

/// What grouping across systems was worked out from, and the result.
#[derive(Clone)]
pub(super) struct Systems {
    pub view: Arc<SystemsView>,
    pub files: Arc<Vec<SystemFile>>,
    pub romm: Arc<HashMap<i64, RommFile>>,
    /// Why there is nothing to group (no RomM import, say).
    pub note: Option<String>,
}

impl Systems {
    /// The same evidence, worked out again for a changed index (a version
    /// chosen) or changed decisions.
    pub(super) fn rebuilt(self, index: &EditionIndex, decisions: &systems::Decisions) -> Self {
        let view = systems::build(index, &self.files, &self.romm, decisions);
        Self {
            view: Arc::new(view),
            ..self
        }
    }
}

/// Reads RomM's import from disk (no network) and works out the groups.
pub(super) fn load(
    library: &Library,
    sources: &Sources,
    index: &EditionIndex,
    saved: &SavedResult,
) -> Systems {
    let files: Vec<SystemFile> = library
        .games
        .iter()
        .map(|game| {
            let verified = sources.verified.get(&game.archive.id);
            SystemFile {
                id: game.archive.id,
                platform: (game.platform != UNKNOWN_PLATFORM).then(|| game.platform.clone()),
                title: game.title.clone(),
                verified: verified.is_some_and(|entries| !entries.is_empty()),
                content: verified
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry.sha1.clone())
                    .collect(),
                catalogue_names: verified
                    .into_iter()
                    .flatten()
                    .map(|entry| entry.game_name.clone())
                    .collect(),
            }
        })
        .collect();
    let (romm, note) = match archivefs_core::identity_source::settings::default_identity_root()
        .map_err(|error| error.to_string())
        .and_then(|root| {
            load_cache(
                &IdentityCacheLocation::new(&root, IdentityProvider::Romm),
                None,
            )
            .map_err(|refusal| format!("{refusal:?}"))
        }) {
        Ok(cache) => {
            let paths: HashMap<std::path::PathBuf, i64> = library
                .games
                .iter()
                .map(|game| (game.archive.absolute_path.clone(), game.archive.id))
                .collect();
            (systems::romm_files(&cache, &paths), None)
        }
        Err(why) => (
            HashMap::new(),
            Some(format!(
                "No RomM import to suggest groups from ({why}). Import RomM in Settings; groups you made still apply."
            )),
        ),
    };
    let decisions = saved
        .as_ref()
        .map(|saved| saved.systems.clone())
        .unwrap_or_default();
    let view = systems::build(index, &files, &romm, &decisions);
    Systems {
        view: Arc::new(view),
        files: Arc::new(files),
        romm: Arc::new(romm),
        note,
    }
}

/// Rows, the group each lead row leads, and (group, member) of each other
/// system's row shown.
pub(super) type Regrouped = (
    Vec<usize>,
    HashMap<i64, usize>,
    HashMap<i64, (usize, usize)>,
);

/// Rows with one row per grouped game: the preferred system's rows stay, the
/// other systems' rows follow them only while the group is expanded. A group
/// whose preferred system has no row in this list (a search, a filter) shows
/// its other systems as usual.
///
/// Returns the rows, the group each lead row leads, and the group and
/// member of each other system's row shown.
pub(super) fn regroup(
    rows: Vec<usize>,
    library: &Library,
    index: &EditionIndex,
    view: &SystemsView,
    expanded: &HashSet<String>,
) -> Regrouped {
    let mut member_of: HashMap<i64, (usize, usize)> = HashMap::new();
    for (group_at, group) in view.groups.iter().enumerate() {
        for (member_at, member) in group.members.iter().enumerate() {
            let games: Vec<i64> = match member.entry {
                Entry::Work(at) => index.works[at]
                    .editions
                    .iter()
                    .flat_map(|edition| &edition.files)
                    .map(|file| file.game)
                    .collect(),
                Entry::File(id) => vec![id],
            };
            for game in games {
                member_of.insert(game, (group_at, member_at));
            }
        }
    }
    let id = |row: usize| library.games[row].archive.id;
    let led: HashSet<usize> = rows
        .iter()
        .filter_map(|row| member_of.get(&id(*row)))
        .filter(|(_, member)| *member == 0)
        .map(|(group, _)| *group)
        .collect();
    let mut others: HashMap<usize, Vec<usize>> = HashMap::new();
    for row in &rows {
        if let Some((group, member)) = member_of.get(&id(*row))
            && *member > 0
            && led.contains(group)
        {
            others.entry(*group).or_default().push(*row);
        }
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut leads = HashMap::new();
    let mut shown_members = HashMap::new();
    for row in rows {
        match member_of.get(&id(row)) {
            Some((group, member)) if *member > 0 && led.contains(group) => {}
            Some((group, 0)) if !leads.values().any(|led| led == group) => {
                out.push(row);
                leads.insert(id(row), *group);
                if expanded.contains(&view.groups[*group].saved.id) {
                    for other in others.remove(group).unwrap_or_default() {
                        shown_members.insert(id(other), member_of[&id(other)]);
                        out.push(other);
                    }
                }
            }
            _ => out.push(row),
        }
    }
    (out, leads, shown_members)
}

/// A change to how games are grouped, saved off the UI thread.
pub(super) enum Change {
    Confirm(Vec<NewGroup>, bool),
    Ungroup(String),
    Remove(String, Box<MemberRef>),
    Undo(String),
    Preferred(String, Option<String>),
    Order(Vec<String>),
    /// Undo an Ungroup or "Not this game".
    UndoSeparation(String),
    /// Forget one (decision id, IGDB id): suggestions may come back.
    SuggestAgain(String, String),
    /// "Not the same game", said to a suggestion.
    Reject(Box<NewGroup>),
    /// Group the same verified title on several systems, one game at a time.
    ConfirmTitle(Box<Suggestion>),
    /// "Not the same game", said to that.
    RejectTitle(Box<Suggestion>),
}

impl State {
    pub(super) fn systems(&self) -> Option<&Systems> {
        self.index()?;
        self.built.as_ref()?.systems.as_ref()
    }

    pub(super) fn change_systems(&mut self, change: Change, context: &egui::Context) {
        let (Some(built), None) = (&self.built, &self.job) else {
            return;
        };
        let Some(current) = built.systems.clone() else {
            return;
        };
        let index = built.index.clone();
        let path = self.settings_path();
        let wake = context.clone();
        let (sender, receiver) = channel();
        super::super::backend::spawn_worker(move || {
            let title_group = |suggestion: &Suggestion| {
                NewGroup::from_same_title(suggestion, &index, &current.files, &current.romm)
            };
            let saved = path.and_then(|path| match change {
                Change::Confirm(groups, batch) => systems::confirm_at(&path, &groups, batch),
                Change::Ungroup(group) => systems::ungroup_at(&path, &group),
                Change::Remove(group, member) => systems::remove_member_at(&path, &group, &member),
                Change::Undo(batch) => systems::undo_batch_at(&path, &batch),
                Change::Preferred(group, platform) => {
                    systems::set_preferred_at(&path, &group, platform.as_deref())
                }
                Change::Order(order) => systems::set_system_order_at(&path, &order),
                Change::UndoSeparation(id) => systems::undo_separation_at(&path, &id),
                Change::SuggestAgain(id, igdb) => systems::suggest_again_at(&path, &id, &igdb),
                Change::Reject(suggestion) => systems::reject_at(&path, &suggestion),
                Change::ConfirmTitle(suggestion) => title_group(&suggestion)
                    .and_then(|group| systems::confirm_at(&path, &[group], false)),
                Change::RejectTitle(suggestion) => {
                    title_group(&suggestion).and_then(|group| systems::reject_at(&path, &group))
                }
            });
            let outcome = saved.map(|saved: Saved| {
                let updated = current.rebuilt(&index, &saved.systems);
                (saved, updated)
            });
            let _ = sender.send(Outcome::SystemsSaved(Box::new(outcome)));
            wake.request_repaint();
        });
        self.job = Some(Job {
            receiver,
            cancel: Arc::new(AtomicBool::new(false)),
            sources: None,
        });
    }

    pub(super) fn toggle_group(&mut self, group: &str) {
        if !self.expanded_groups.remove(group) {
            self.expanded_groups.insert(group.to_string());
        }
        self.version += 1;
    }

    /// The group a lead row leads: (group, expanded).
    pub(super) fn group_lead(&self, game: i64) -> Option<(&Group, bool)> {
        let at = *self.projection.as_ref()?.group_leads.get(&game)?;
        let group = self.systems()?.view.groups.get(at)?;
        Some((group, self.expanded_groups.contains(&group.saved.id)))
    }

    /// For another system's row shown under its group's lead.
    pub(super) fn group_member_row(&self, game: i64) -> Option<(&Group, usize)> {
        let (group, member) = *self.projection.as_ref()?.group_rows.get(&game)?;
        Some((self.systems()?.view.groups.get(group)?, member))
    }
}

/// Shown where no choice or order of systems decides: no evidence here says
/// which system had the original release.
pub(super) const ORIGINAL_UNKNOWN: &str = "Which system had the original release is not known. \
     Choose a system for this game, or set your order of systems.";

/// Said as well when RomM gave the versions different ids.
const ROMM_DIFFERS: &str = "RomM lists them as separate games. It often does that for \
one game's versions on different systems, so please check.";
/// Said under the same verified title on other systems.
pub(super) const SAME_TITLE_ONLY: &str = "Your catalogues verified these under the same title. \
     Two different games can share a title, so nothing is grouped unless you say so.";

/// Systems by the names shown everywhere else (`Sega Mega Drive`), not by id.
fn system_names(ids: &[String]) -> String {
    let names: Vec<&str> = ids.iter().map(|id| name_of(id)).collect();
    names.join(", ")
}

fn release_text(member: &systems::Member) -> String {
    let mut parts = vec![name_of(&member.platform).to_owned()];
    if !member.checked && !member.verified {
        parts.push("matched by RomM by name or path only".into());
    }
    parts.join(" · ")
}

fn systems_list(members: &[systems::Member]) -> String {
    members
        .iter()
        .map(|member| name_of(&member.platform))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A member's verified catalogue names: what tells its versions apart.
fn names_text(names: &[String]) -> String {
    const SHOWN: usize = 3;
    let mut text = names
        .iter()
        .take(SHOWN)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("; ");
    if names.len() > SHOWN {
        text.push_str(&format!("; and {} more", names.len() - SHOWN));
    }
    text
}

impl App {
    /// The badge's text for a group's lead row: how many systems it is on.
    pub(in crate::gui_v2) fn group_badge_prefix(
        &self,
        game: i64,
    ) -> Option<(String, String, bool)> {
        let (group, expanded) = self.one_per_game.group_lead(game)?;
        let text = format!("{} systems", group.members.len());
        let hover = format!(
            "The same game on {}. Opens on {} ({}).\n{}",
            systems_list(&group.members),
            name_of(&group.members[0].platform),
            group.preferred.label(),
            if expanded {
                "Hide the other systems"
            } else {
                "Show the other systems"
            }
        );
        Some((text, hover, expanded))
    }

    /// The Systems part of a game's panel: its other systems, the system it
    /// opens on, and ungrouping; or a suggestion to group it.
    pub(in crate::gui_v2) fn systems_panel(&mut self, ui: &mut egui::Ui, game: &Game) {
        let across = self.one_per_game.view.across_systems;
        let one_row = across && self.one_per_game.view.enabled;
        let mut show_one_row = false;
        let Some(current) = self.one_per_game.systems().cloned() else {
            return;
        };
        let Some(index) = self.one_per_game.index().cloned() else {
            return;
        };
        let entry = systems::entry_of(&index, game.archive.id);
        let idle = !self.one_per_game.busy();
        let mut change = None;
        let mut open = None;
        ui.push_id(("v2_systems", game.archive.id), |ui| {
            if let Some(group) = current.view.group_of(entry) {
                ui.label(
                    RichText::new(format!("On {} systems", group.members.len())).strong(),
                );
                ui.small(format!(
                    "Opens on {}: {}. {}",
                    name_of(&group.members[0].platform),
                    group.preferred.label(),
                    group.saved.tier.label()
                ));
                if group.preferred == systems::Preferred::Automatic {
                    ui.small(ORIGINAL_UNKNOWN);
                }
                if group.absent > 0 {
                    ui.small(format!(
                        "Also {} not in your library now; kept in the group.",
                        count(group.absent, "system", "systems")
                    ));
                }
                for member in &group.members {
                    ui.horizontal_wrapped(|ui| {
                        let this = member.entry == entry;
                        ui.label(release_text(member));
                        if ui
                            .add_enabled(!this, egui::Button::new("Open"))
                            .on_hover_text("Open this system's version, to play it")
                            .on_disabled_hover_text("This game")
                            .clicked()
                        {
                            open = Some(member.lead);
                        }
                        let preferred = group.saved.preferred.as_deref() == Some(&member.platform);
                        if !preferred
                            && ui
                                .add_enabled(idle, egui::Button::new("Open on this system"))
                                .on_hover_text("Show this game on this system first")
                                .clicked()
                        {
                            change = Some(Change::Preferred(
                                group.saved.id.clone(),
                                Some(member.platform.clone()),
                            ));
                        }
                        if ui
                            .add_enabled(idle, egui::Button::new("Not this game"))
                            .on_hover_text("Take this system out of the group. It is not suggested for this game again until you undo it")
                            .clicked()
                            && let Some(saved) = systems::member_to_saved(
                                member.entry,
                                &index,
                                &current.files,
                                &current.romm,
                            )
                        {
                            change = Some(Change::Remove(
                                group.saved.id.clone(),
                                Box::new(saved),
                            ));
                        }
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    if group.saved.preferred.is_some()
                        && ui
                            .add_enabled(idle, egui::Button::new("Use my order of systems"))
                            .clicked()
                    {
                        change = Some(Change::Preferred(
                            group.saved.id.clone(),
                            None,
                        ));
                    }
                    if ui
                        .add_enabled(idle, egui::Button::new("Ungroup"))
                        .on_hover_text("Show each system separately again. Not suggested again until you undo it")
                        .clicked()
                    {
                        change = Some(Change::Ungroup(group.saved.id.clone()));
                    }
                    if !one_row
                        && ui
                            .button("Show as one row in Game Library")
                            .on_hover_text("Turns on One per Game and its option to group the same game across systems. Both are under View in Game Library")
                            .clicked()
                    {
                        show_one_row = true;
                    }
                });
                ui.separator();
            } else if let Some(separated) = current
                .view
                .separated
                .iter()
                .find(|s| s.entries.contains(&entry))
            {
                ui.label(RichText::new("Kept apart by you").strong());
                ui.small(format!(
                    "You separated {} ({}). It stays apart through scans and restarts until you change it.",
                    separated.title,
                    system_names(&separated.platforms)
                ));
                ui.horizontal_wrapped(|ui| {
                    if separated.can_undo
                        && ui
                            .add_enabled(idle, egui::Button::new("Undo"))
                            .on_hover_text("Undo this decision: a group comes back as it was; a suggestion you turned down is offered again")
                            .clicked()
                    {
                        change = Some(Change::UndoSeparation(separated.id.clone()));
                    }
                    if ui
                        .add_enabled(idle, egui::Button::new("Suggest again"))
                        .on_hover_text("Forget this decision; nothing is grouped until you confirm")
                        .clicked()
                    {
                        change = Some(Change::SuggestAgain(
                            separated.id.clone(),
                            separated.igdb.clone(),
                        ));
                    }
                });
                ui.separator();
            } else if let Some(suggestion) = current
                .view
                .suggestions
                .iter()
                .find(|s| across && s.members.iter().any(|m| m.entry == entry))
            {
                ui.label(RichText::new("Also on other systems?").strong());
                ui.small(format!(
                    "RomM gives these the same game id: {}. {} Nothing is grouped until you confirm.",
                    systems_list(&suggestion.members),
                    suggestion.tier.label()
                ));
                let text = match &suggestion.extends {
                    Some(_) => "Add to its group",
                    None => "Group as one game",
                };
                let new_group = || {
                    NewGroup::from_suggestion(suggestion, &index, &current.files, &current.romm)
                };
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled(idle, egui::Button::new(text)).clicked() {
                        change = Some(Change::Confirm(vec![new_group()], false));
                    }
                    if ui
                        .add_enabled(idle, egui::Button::new("Not the same game"))
                        .on_hover_text(
                            "Keep these apart without grouping. Remembered through restarts and RomM refreshes; Undo or Suggest again reverses it.",
                        )
                        .clicked()
                    {
                        change = Some(Change::Reject(Box::new(new_group())));
                    }
                });
                ui.separator();
            }
            let group_at = current.view.group_index(entry);
            // RomM's suggestion above already asks the same question.
            let asked = across
                && current
                    .view
                    .suggestions
                    .iter()
                    .any(|s| s.members.iter().any(|m| m.entry == entry));
            for (at, same) in current.view.same_title(entry).enumerate() {
                let others: Vec<_> = same
                    .members
                    .iter()
                    .filter(|other| other.member.entry != entry)
                    // Its own group's systems are listed above.
                    .filter(|other| {
                        group_at.is_none()
                            || current.view.group_index(other.member.entry) != group_at
                    })
                    .collect();
                if others.is_empty() {
                    continue;
                }
                ui.push_id(("same_title", at), |ui| {
                    ui.label(RichText::new("Also in your library on").strong());
                    if let Some(this) = same.members.iter().find(|m| m.member.entry == entry) {
                        ui.small(format!("This one: {}", names_text(&this.names)));
                    }
                    for other in others {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(format!(
                                "{} · {}",
                                name_of(&other.member.platform),
                                names_text(&other.names)
                            ))
                            .on_hover_text(other.names.join("\n"));
                            if ui
                                .button("Open")
                                .on_hover_text("Open this system's version, to play it")
                                .clicked()
                            {
                                open = Some(other.member.lead);
                            }
                        });
                    }
                    ui.small(SAME_TITLE_ONLY);
                    if same.romm_differs {
                        ui.small(ROMM_DIFFERS);
                    }
                    if let Some(suggestion) = same.group.as_ref().filter(|_| !asked) {
                        ui.horizontal_wrapped(|ui| {
                            let text = match &suggestion.extends {
                                Some(_) => "Add to its group",
                                None => "Group as one game",
                            };
                            if ui
                                .add_enabled(idle, egui::Button::new(text))
                                .on_hover_text("Nothing is renamed, moved or merged. Ungroup takes it back")
                                .clicked()
                            {
                                change = Some(Change::ConfirmTitle(Box::new(suggestion.clone())));
                            }
                            if ui
                                .add_enabled(idle, egui::Button::new("Not the same game"))
                                .on_hover_text("Keep these apart. Remembered through restarts; Undo or Suggest again reverses it")
                                .clicked()
                            {
                                change = Some(Change::RejectTitle(Box::new(suggestion.clone())));
                            }
                        });
                    }
                    ui.separator();
                });
            }
            if let Some(message) = &self.one_per_game.message {
                ui.colored_label(ui.visuals().warn_fg_color, message);
            }
        });
        if show_one_row {
            let before = self.one_per_game.view;
            self.one_per_game.view.enabled = true;
            self.one_per_game.view.across_systems = true;
            self.one_per_game_view_changed(before);
        }
        if let Some(change) = change {
            self.one_per_game.change_systems(change, ui.ctx());
        }
        if let Some(game) = open {
            self.go(Route::Game(game));
        }
    }

    /// Reviewing suggested groups: strong ones, likely ones only when asked,
    /// what was kept apart, Undo for batches and the order of systems.
    pub(in crate::gui_v2) fn systems_review_window(&mut self, context: &egui::Context) {
        if !self.one_per_game.review_open {
            return;
        }
        let Some(current) = self.one_per_game.systems().cloned() else {
            return;
        };
        let Some(index) = self.one_per_game.index().cloned() else {
            return;
        };
        let decisions = self
            .one_per_game
            .built
            .as_ref()
            .and_then(|built| built.saved.as_ref().ok())
            .map(|saved| saved.systems.clone())
            .unwrap_or_default();
        let idle = !self.one_per_game.busy();
        let mut open = true;
        let mut change = None;
        let mut include_likely = self.one_per_game.review_likely;
        crate::ui::components::centered_window("Same game on several systems")
            .open(&mut open)
            .default_width(560.0)
            .show(context, |ui| {
                let view = &current.view;
                if let Some(note) = &current.note {
                    ui.colored_label(ui.visuals().warn_fg_color, note);
                }
                ui.label(format!(
                    "{} grouped. Suggested: {} strong, {} likely, {} to check one game at a time. {} kept apart.",
                    count(view.groups.len(), "game", "games"),
                    thousands(view.count(Tier::Strong)),
                    thousands(view.count(Tier::Likely)),
                    thousands(view.count(Tier::Review)),
                    thousands(view.blocked.len()),
                ));
                ui.small("Suggestions come from RomM's IGDB ids. A shared id is a reason to suggest, not proof: nothing is grouped until you confirm, and a group never changes a game's identity, name or files.");
                ui.checkbox(&mut include_likely, "Include likely matches");
                ui.small(Tier::Likely.label());
                ui.small(format!(
                    "{}. Never confirmed in a batch: open the game to group or keep apart.",
                    Tier::Review.label()
                ));
                let candidates = systems::batch_candidates(view, include_likely);
                ui.label(RichText::new(format!(
                    "Confirming groups {}:",
                    count(candidates.len(), "game", "games")
                )).strong());
                egui::ScrollArea::vertical()
                    .id_salt("v2_systems_candidates")
                    .max_height(260.0).min_scrolled_height(260.0)
                    .show(ui, |ui| {
                        for suggestion in &candidates {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(&suggestion.title);
                                ui.small(format!(
                                    "{}{} · {}",
                                    if suggestion.extends.is_some() { "add to group · " } else { "" },
                                    systems_list(&suggestion.members),
                                    match suggestion.tier {
                                        Tier::Strong => "strong",
                                        _ => "likely",
                                    }
                                ));
                            });
                        }
                    });
                let confirm = ui.add_enabled(
                    idle && !candidates.is_empty(),
                    egui::Button::new(format!(
                        "Confirm {}",
                        count(candidates.len(), "group", "groups")
                    )),
                );
                if confirm
                    .on_hover_text("One batch: one Undo takes all of it out again")
                    .clicked()
                {
                    let groups = NewGroup::from_suggestions(
                        &candidates,
                        &index,
                        &current.files,
                        &current.romm,
                    );
                    change = Some(Change::Confirm(groups, true));
                }
                if !decisions.batches.is_empty() {
                    ui.separator();
                    ui.label(RichText::new("Confirmed batches").strong());
                    for batch in decisions.batches.iter().rev() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(format!(
                                "{}: {}, {}{}",
                                batch.created_at,
                                count(batch.groups, "game", "games"),
                                count(batch.members_added, "system", "systems"),
                                if batch.included_likely { ", with likely matches" } else { "" }
                            ));
                            if ui.add_enabled(idle, egui::Button::new("Undo")).clicked() {
                                change = Some(Change::Undo(batch.id.clone()));
                            }
                        });
                    }
                }
                ui.separator();
                ui.label(RichText::new("Your order of systems").strong());
                ui.small("A grouped game opens on the first of its systems in this order, unless you chose a system for that game.");
                let mut order = decisions.preferred_systems.clone();
                let mut systems_here: Vec<String> = view
                    .groups
                    .iter()
                    .flat_map(|group| group.members.iter().map(|m| m.platform.clone()))
                    .collect();
                systems_here.sort();
                systems_here.dedup();
                for system in &systems_here {
                    if !order.contains(system) {
                        order.push(system.clone());
                    }
                }
                let mut moved = None;
                for (at, system) in order.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.add_enabled(idle && at > 0, egui::Button::new("Move up").small()).clicked() {
                            moved = Some((at, at - 1));
                        }
                        if ui
                            .add_enabled(idle && at + 1 < order.len(), egui::Button::new("Move down").small())
                            .clicked()
                        {
                            moved = Some((at, at + 1));
                        }
                        ui.label(name_of(system));
                    });
                }
                if let Some((from, to)) = moved {
                    order.swap(from, to);
                    change = Some(Change::Order(order));
                }
                if !view.separated.is_empty() {
                    ui.separator();
                    egui::CollapsingHeader::new(format!(
                        "Kept apart by you ({})",
                        thousands(view.separated.len())
                    ))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("v2_systems_separated")
                            .max_height(200.0).min_scrolled_height(200.0)
                            .show(ui, |ui| {
                                for separated in &view.separated {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.small(format!(
                                            "{} ({})",
                                            separated.title,
                                            system_names(&separated.platforms)
                                        ));
                                        if separated.can_undo
                                            && ui.add_enabled(idle, egui::Button::new("Undo").small()).clicked()
                                        {
                                            change = Some(Change::UndoSeparation(separated.id.clone()));
                                        }
                                        if ui
                                            .add_enabled(idle, egui::Button::new("Suggest again").small())
                                            .clicked()
                                        {
                                            change = Some(Change::SuggestAgain(
                                                separated.id.clone(),
                                                separated.igdb.clone(),
                                            ));
                                        }
                                    });
                                }
                            });
                    });
                }
                if !view.blocked.is_empty() {
                    ui.separator();
                    egui::CollapsingHeader::new(format!(
                        "Kept apart ({})",
                        thousands(view.blocked.len())
                    ))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("v2_systems_blocked")
                            .max_height(200.0).min_scrolled_height(200.0)
                            .show(ui, |ui| {
                                for blocked in &view.blocked {
                                    ui.small(format!(
                                        "{} ({}): {}",
                                        blocked.title,
                                        system_names(&blocked.platforms),
                                        blocked.reason
                                    ));
                                }
                            });
                    });
                }
                for problem in &view.problems {
                    ui.colored_label(ui.visuals().warn_fg_color, problem);
                }
            });
        self.one_per_game.review_open = open;
        self.one_per_game.review_likely = include_likely;
        if let Some(change) = change {
            self.one_per_game.change_systems(change, context);
        }
    }
}
