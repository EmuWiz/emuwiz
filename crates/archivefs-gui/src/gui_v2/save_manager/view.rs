//! Drawing for the Save Manager.

use super::*;

const CHECK_HELP: &str = "Reads the disc code inside this one game file. The file is only read.";
const SHOT: egui::Vec2 = egui::vec2(150.0, 112.0);

pub(in crate::gui_v2) fn show(
    ui: &mut egui::Ui,
    state: &mut State,
    artwork: &mut crate::gui_v2::artwork::Artwork,
) -> Option<Request> {
    state.poll(ui.ctx());
    if !state.started {
        state.started = true;
        state.refresh(ui.ctx());
    }
    let idle = state.job.is_none();
    ui.horizontal_wrapped(|ui| {
        if action_button(ui, "Look again", ActionStyle::Secondary, idle).clicked() {
            state.refresh(ui.ctx());
        }
        if let Some(busy) = &state.busy {
            ui.spinner();
            ui.label(busy);
            if state.job.as_ref().is_some_and(Worker::slow)
                && action_button(ui, "Stop waiting", ActionStyle::Quiet, true).clicked()
            {
                state.stop_waiting();
            }
        } else {
            let states = state
                .library
                .entries
                .iter()
                .filter(|entry| entry.is_state())
                .count();
            ui.label(format!(
                "{} game(s)  ·  {} memory-card save(s) on {} card(s)  ·  {states} save state(s)",
                state
                    .games
                    .iter()
                    .filter(|game| game.product_code.is_some() || game.vmu_file.is_some())
                    .count(),
                state.library.entries.len() - states,
                state.library.cards.len(),
            ));
        }
    });
    export_folder(ui, state, idle);
    skipped(ui, state);
    notice(ui, state);
    ui.add_space(4.0);
    let cards = format!("Memory cards ({})", state.library.cards.len());
    let backups = format!(
        "Backups ({})",
        state.kept.card_backups.len() + state.kept.backups.len()
    );
    let waiting = format!(
        "Cheat Finder saves ({})",
        state.kept.recoveries.len() + state.kept.preserved_cards.len()
    );
    if let Some(tab) = tab_row(
        ui,
        &[
            (Tab::Games, "By game"),
            (Tab::Cards, &cards),
            (Tab::Backups, &backups),
            (Tab::Recovery, &waiting),
        ],
        state.tab,
    ) {
        state.tab = tab;
    }
    ui.add_space(4.0);
    let request = match state.tab {
        Tab::Games => games(ui, state, artwork, idle),
        Tab::Cards => cards_tab(ui, state, idle),
        Tab::Backups => {
            backups_tab(ui, state, idle);
            None
        }
        Tab::Recovery => {
            recovery_tab(ui, state, idle);
            None
        }
    };
    if !state.library.problems.is_empty() {
        ui.add_space(6.0);
        ui.collapsing(
            format!("Not read ({})", state.library.problems.len()),
            |ui| {
                for problem in &state.library.problems {
                    ui.label(problem);
                }
            },
        );
    }
    // What was just linked is on its way before the page can be left.
    state.poll_links(ui.ctx());
    if state
        .links_job
        .as_ref()
        .is_some_and(|job| job.worker.slow())
    {
        ui.label(
            "The last links or checks are not saved yet: the storage EmuWiz keeps its data on \
             does not answer.",
        );
    }
    request.or_else(|| state.request.take())
}

/// Save folders that were left alone, in plain sight.
fn skipped(ui: &mut egui::Ui, state: &State) {
    let skipped = &state.library.skipped;
    if skipped.is_empty() {
        return;
    }
    ui.colored_label(
        ui.visuals().warn_fg_color,
        format!(
            "{} save location(s) skipped: saves are only read from local storage.",
            skipped.len()
        ),
    );
    for folder in skipped.iter().take(4) {
        ui.horizontal_wrapped(|ui| {
            storage_badge(ui, folder.storage);
            ui.label(
                egui::RichText::new(format!(
                    "{}: {} — {}.",
                    folder.what,
                    folder.path.display(),
                    folder.because
                ))
                .small(),
            );
        });
    }
    if skipped.len() > 4 {
        ui.collapsing(format!("{} more", skipped.len() - 4), |ui| {
            for folder in &skipped[4..] {
                ui.label(format!(
                    "{} ({}): {} — {}.",
                    folder.what,
                    folder.storage.label(),
                    folder.path.display(),
                    folder.because
                ));
            }
        });
    }
}

/// Every disc check under way, whichever game is shown.
fn disc_jobs(ui: &mut egui::Ui, state: &State) {
    for job in &state.disc_jobs {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            let file = located(&job.path, job.storage);
            if job.cancelled() {
                ui.label(format!("Stopping the check of {file}…"));
                return;
            }
            ui.label(format!(
                "Reading the disc code of {file}… {} s",
                job.started.elapsed().as_secs()
            ));
            if action_button(ui, "Cancel check", ActionStyle::Quiet, true).clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        });
    }
}

/// Disc checks under way and the last result, floating: they neither move the page under the pointer nor
/// scroll out of sight.
fn notice(ui: &mut egui::Ui, state: &mut State) {
    if state.message.is_none() && state.disc_jobs.is_empty() {
        return;
    }
    egui::Area::new(egui::Id::new("save_manager_notice"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-24.0, -84.0))
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(520.0);
                disc_jobs(ui, state);
                if let Some((ok, text)) = state.message.clone() {
                    let (title, tone) = if ok {
                        ("Done", StatusTone::Success)
                    } else {
                        ("Not done", StatusTone::Blocked)
                    };
                    banner(ui, title, &text, tone);
                    if action_button(ui, "Close", ActionStyle::Quiet, true).clicked() {
                        state.message = None;
                    }
                }
            });
        });
}

fn export_folder(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let Some(folders) = state.folders.clone() else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new(format!("Exports go to {}", in_home(&folders.exports))).small(),
        )
        .on_hover_text(folders.exports.display().to_string());
        if action_button(ui, "Change…", ActionStyle::Quiet, idle).clicked() {
            state.choose_export_folder(ui.ctx());
        }
    });
}

fn in_home(path: &Path) -> String {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn when(unix: Option<i64>) -> String {
    unix.map_or_else(
        || "-".to_string(),
        |unix| crate::gui_v2::save_snapshots::format_unix_seconds(unix.max(0) as u64),
    )
}

fn tone(strength: Strength) -> StatusTone {
    match strength {
        Strength::DiscVerified | Strength::DiscChecked => StatusTone::Success,
        Strength::RecordedByEmulator | Strength::ChosenByYou => StatusTone::Info,
        Strength::PossibleByName | Strength::SuggestedByCatalogue => StatusTone::Warning,
        Strength::NotInLibrary => StatusTone::Pending,
    }
}

/// `2 saves · 1 state`.
fn counts(library: &SaveLibrary, game: &GameSaves) -> String {
    let states = game
        .entries
        .iter()
        .filter(|index| library.entries[**index].is_state())
        .count();
    let saves = game.entries.len() - states;
    let mut parts = Vec::new();
    if saves > 0 {
        parts.push(format!(
            "{saves} card save{}",
            if saves == 1 { "" } else { "s" }
        ));
    }
    if states > 0 {
        parts.push(format!(
            "{states} state{}",
            if states == 1 { "" } else { "s" }
        ));
    }
    parts.join("  ·  ")
}

fn games(
    ui: &mut egui::Ui,
    state: &mut State,
    artwork: &mut crate::gui_v2::artwork::Artwork,
    idle: bool,
) -> Option<Request> {
    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.search)
                .hint_text("Search by game or disc code")
                .desired_width(240.0),
        );
        for (value, label) in [
            (PlatformFilter::All, "All consoles"),
            (PlatformFilter::Ps1, "PS1"),
            (PlatformFilter::Ps2, "PS2"),
            (PlatformFilter::Dreamcast, "Dreamcast"),
        ] {
            ui.selectable_value(&mut state.platform, value, label);
        }
        ui.separator();
        for (value, label) in [
            (LinkFilter::All, "All"),
            (LinkFilter::Linked, "In my library"),
            (LinkFilter::Unlinked, "Not matched"),
        ] {
            ui.selectable_value(&mut state.link, value, label);
        }
    });
    if state.games.is_empty() {
        if idle {
            card(ui, |ui| {
                ui.strong("No saves yet");
                ui.label(
                    "No saves were found in the save folders of DuckStation, PCSX2, RetroArch, \
                     RPCS3 or Flycast. Save in a game, then use “Look again”.",
                );
            });
        }
        return None;
    }
    let visible = state.visible();
    if visible.is_empty() {
        ui.label("No saves match this search and these filters.");
        return None;
    }
    let mut pick = None;
    let mut request = None;
    if ui.available_width() >= 860.0 {
        let list_width = (ui.available_width() * 0.36).clamp(300.0, 440.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(list_width, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| pick = list(ui, state, &visible, 620.0),
            );
            ui.add_space(8.0);
            ui.vertical(|ui| request = detail(ui, state, artwork, &visible, idle));
        });
    } else {
        pick = list(ui, state, &visible, 220.0);
        ui.add_space(6.0);
        request = detail(ui, state, artwork, &visible, idle);
    }
    if let Some(key) = pick {
        state.selected = Some(key);
        state.linking = None;
    }
    request
}

fn list(ui: &mut egui::Ui, state: &State, visible: &[usize], height: f32) -> Option<String> {
    let mut pick = None;
    egui::ScrollArea::vertical()
        .id_salt("save_manager_games")
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for at in visible {
                let game = &state.games[*at];
                let key = game.key();
                let selected = state.selected.as_ref() == Some(&key);
                let response = ui
                    .push_id(("save_manager_game", &key), |ui| {
                        let frame = egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .corner_radius(8)
                            .fill(if selected {
                                ui.visuals().selection.bg_fill.gamma_multiply(0.45)
                            } else {
                                egui::Color32::TRANSPARENT
                            });
                        frame
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(state.title(*at)).strong(),
                                    )
                                    .truncate()
                                    .selectable(false),
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(format!(
                                            "{}  ·  {}",
                                            game.product_code
                                                .as_deref()
                                                .or(game.vmu_file.as_deref())
                                                .unwrap_or("no game code"),
                                            counts(&state.library, game)
                                        ))
                                        .small(),
                                    )
                                    .truncate()
                                    .selectable(false),
                                );
                                ui.horizontal(|ui| {
                                    status_badge(
                                        ui,
                                        match game.platform {
                                            CardPlatform::PlayStation => "PS1",
                                            CardPlatform::PlayStation2 => "PS2",
                                            CardPlatform::Dreamcast => "Dreamcast",
                                        },
                                        StatusTone::Pending,
                                    );
                                    if game.product_code.is_some()
                                        && state.library_known
                                        && state.associations.get(*at).is_some()
                                    {
                                        let strength = state.strength(*at);
                                        status_badge(ui, strength.label(), tone(strength));
                                    }
                                });
                            })
                            .response
                    })
                    .inner
                    .interact(egui::Sense::click());
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::SelectableLabel,
                        true,
                        selected,
                        state.title(*at),
                    )
                });
                if response.has_focus() {
                    ui.painter().rect_stroke(
                        response.rect,
                        8,
                        ui.visuals().selection.stroke,
                        egui::StrokeKind::Inside,
                    );
                }
                if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    pick = Some(key);
                }
            }
        });
    pick
}

fn detail(
    ui: &mut egui::Ui,
    state: &mut State,
    artwork: &mut crate::gui_v2::artwork::Artwork,
    visible: &[usize],
    idle: bool,
) -> Option<Request> {
    // A selection a filter hides is not shown as if it were in the list.
    let at = visible
        .iter()
        .copied()
        .find(|at| state.selected.as_ref() == Some(&state.games[*at].key()))
        .or_else(|| visible.first().copied())?;
    let game = state.games[at].clone();
    state.want_shots(ui.ctx(), &game);
    let cover_of = cover_game(state, at);
    let mut request = None;
    let mut act = None;
    let mut repair = None;
    let mut answer = None;
    card(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.heading(state.title(at));
        ui.label(format!(
            "{}  ·  {}  ·  {}",
            game.platform.label(),
            game.product_code
                .as_deref()
                .or(game.vmu_file.as_deref())
                .unwrap_or("no game code"),
            counts(&state.library, &game)
        ));
        if game.platform == CardPlatform::Dreamcast {
            ui.label(
                "Dreamcast saves carry no disc code, so they are listed by the name each game \
                 gives its save and are not tied to a game in your library.",
            );
        } else if game.product_code.is_some() {
            if let Some(id) = cover_of {
                game_picture(ui, artwork, id);
            }
            request = association(ui, state, at, &game);
        } else {
            ui.label(
                "These saves carry no disc code, so EmuWiz does not tie them to a game. Console \
                 settings are usually listed here.",
            );
        }
        ui.add_space(6.0);
        let sources: std::collections::BTreeSet<&Path> = game
            .entries
            .iter()
            .map(|index| state.library.entries[*index].source.as_path())
            .collect();
        if action_button(
            ui,
            format!("Back up everything here ({})", sources.len()),
            ActionStyle::Primary,
            idle,
        )
        .on_hover_text(
            "Copies each card and state listed here and checks every copy. A card is copied whole.",
        )
        .clicked()
        {
            act = Some(Act::BackUp(game.entries.clone()));
        }
    });
    let (saves, states): (Vec<usize>, Vec<usize>) = game
        .entries
        .iter()
        .partition(|index| !state.library.entries[**index].is_state());
    if !saves.is_empty() {
        ui.add_space(6.0);
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong(format!("On memory cards ({})", saves.len()));
            for index in &saves {
                ui.separator();
                save_picture(ui, state, *index);
                card_save(
                    ui,
                    state,
                    *index,
                    idle,
                    &mut act,
                    &mut request,
                    &mut repair,
                    &mut answer,
                );
            }
        });
    }
    if !states.is_empty() {
        ui.add_space(6.0);
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong(format!("Save states ({})", states.len()));
            ui.label(
                egui::RichText::new(
                    "A save state only loads in the emulator, and usually the version, that made \
                     it. Keep a memory-card save as well.",
                )
                .small(),
            );
            if states.len() > MAX_SHOTS {
                ui.label(
                    egui::RichText::new(format!(
                        "Screenshots are shown for the newest {MAX_SHOTS}."
                    ))
                    .small(),
                );
            }
            for index in &states {
                ui.separator();
                save_state(ui, state, *index, idle, &mut act);
            }
        });
    }
    answer_restore(state, ui.ctx(), answer);
    if let Some((card, save)) = repair {
        state.prepare_repair(ui.ctx(), card, save);
    }
    if let Some(act) = act {
        state.act(ui.ctx(), act);
    }
    // Looked at again, off this thread, before it is opened.
    if let Some(Request::OpenCard(path)) = request {
        state.open_card(ui.ctx(), path);
        request = None;
    }
    request
}

/// The picture a Dreamcast save carries, above its details.
fn save_picture(ui: &mut egui::Ui, state: &mut State, index: usize) {
    let library = state.library.clone();
    let entry = &library.entries[index];
    let EntryKind::CardSave { name, .. } = &entry.kind else {
        return;
    };
    if let Some(icon) = library.icons.get(&(entry.source.clone(), name.clone())) {
        let key = format!("{}:{name}", entry.source.display());
        state.icons.show(ui, &key, icon);
    } else {
        super::super::save_icon::placeholder(ui, entry.platform.label(), name);
    }
}

/// The library copy whose artwork stands for these saves: a local copy first.
fn cover_game(state: &State, at: usize) -> Option<i64> {
    let copies = &state.associations.get(at)?.copies;
    copies
        .iter()
        .find(|copy| copy.storage == Storage::Local)
        .or(copies.first())
        .map(|copy| copy.id)
}

/// The game's own cover, else its title screen, from images EmuWiz already has
/// (local files and the thumbnail cache; nothing is fetched for this page).
/// Nothing is drawn, and no space kept, while neither exists.
fn game_picture(ui: &mut egui::Ui, artwork: &mut crate::gui_v2::artwork::Artwork, game: i64) {
    use crate::gui_v2::{artwork::Picture, media_sources::Kind};
    let mut found = None;
    for kind in [Kind::Cover, Kind::Screenshot(0)] {
        let key = artwork.request_local(game, kind);
        if let Some(Picture::Ready { texture, .. }) = artwork.pictures.get(&key) {
            found = Some(texture.clone());
            break;
        }
    }
    let Some(texture) = found else { return };
    let size = texture.size_vec2();
    let side = egui::vec2(160.0, 160.0);
    let factor = (side.x / size.x).min(side.y / size.y).min(1.0);
    ui.add(egui::Image::new((texture.id(), size * factor)).corner_radius(6.0));
}

/// Which library game these saves belong to, and how that is known.
fn association(
    ui: &mut egui::Ui,
    state: &mut State,
    at: usize,
    game: &GameSaves,
) -> Option<Request> {
    if !state.library_known {
        // Loading, or it could not be loaded: nothing can be said either way.
        ui.label("Your library is not loaded, so these saves are not matched to games yet.");
        return None;
    }
    let Some(association) = state.associations.get(at).cloned() else {
        let waiting = crowded(&mut state.given_up);
        ui.label(if waiting {
            NOT_ANSWERING
        } else {
            "Matching these saves to your library…"
        });
        return None;
    };
    let mut request = None;
    let mut check = None;
    let mut choose = None;
    ui.horizontal_wrapped(|ui| {
        status_badge(ui, association.strength.label(), tone(association.strength));
        ui.label(association.strength.explanation());
    });
    if !association.copies.is_empty()
        && association
            .copies
            .iter()
            .all(|copy| copy.storage != Storage::Local)
    {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "No local copy was found. These files are on remote-backed or unknown storage, which may be slow or not connected.",
        );
    }
    for copy in association.copies.iter().take(8) {
        let Some(found) = state.library_game(copy.id).cloned() else {
            continue;
        };
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(&found.title);
            storage_badge(ui, copy.storage);
            if association.copies.len() > 1 {
                status_badge(ui, copy.strength.label(), tone(copy.strength));
            }
        });
        ui.label(egui::RichText::new(found.path.display().to_string()).small());
        ui.horizontal_wrapped(|ui| {
            if action_button(ui, "Open game", ActionStyle::Secondary, true).clicked() {
                request = Some(Request::OpenGame(copy.id));
            }
            if copy.strength < Strength::DiscChecked
                && check_button(ui, state, copy.id, copy.storage)
            {
                check = Some(found.clone());
            }
            if !copy.strength.is_link()
                && !association.strength.is_link()
                && action_button(ui, "Link", ActionStyle::Quiet, true).clicked()
            {
                choose = Some(found.path.clone());
            }
        });
        if let Some(note) = state.disc_notes.get(&copy.id) {
            ui.label(egui::RichText::new(note).small());
        }
    }
    if association.copies.len() > 8 {
        ui.label(format!("…and {} more", association.copies.len() - 8));
    }
    if state.links.chosen(game).is_some()
        && action_button(ui, "Remove my link", ActionStyle::Quiet, true).clicked()
    {
        state.unlink(game);
    }
    let key = game.key();
    if !association.strength.is_link() {
        let open = state.linking.as_ref() == Some(&key);
        if action_button(
            ui,
            if open { "Cancel" } else { "Find the game…" },
            ActionStyle::Quiet,
            true,
        )
        .clicked()
        {
            state.linking = (!open).then(|| key.clone());
            state.link_search.clear();
        }
        if open {
            ui.add(
                egui::TextEdit::singleline(&mut state.link_search)
                    .hint_text("Type part of the game's name")
                    .desired_width(280.0),
            );
            let needle = state.link_search.trim().to_lowercase();
            if needle.chars().count() >= 2 {
                let mut shown = 0;
                let candidates: Vec<LibraryGame> = state
                    .library_games
                    .iter()
                    .filter(|candidate| {
                        state.offered(game, candidate)
                            && candidate.title.to_lowercase().contains(&needle)
                    })
                    .take(9)
                    .cloned()
                    .collect();
                for candidate in &candidates {
                    if shown == 8 {
                        ui.label("…type more to narrow this down");
                        break;
                    }
                    shown += 1;
                    ui.horizontal_wrapped(|ui| {
                        ui.label(&candidate.title);
                        if let Some(storage) = state.storage_of(candidate.id) {
                            storage_badge(ui, storage);
                            if check_button(ui, state, candidate.id, storage) {
                                check = Some(candidate.clone());
                            }
                        }
                        if action_button(ui, "Link", ActionStyle::Quiet, true).clicked() {
                            choose = Some(candidate.path.clone());
                        }
                    });
                    ui.label(egui::RichText::new(candidate.path.display().to_string()).small());
                    if let Some(note) = state.disc_notes.get(&candidate.id) {
                        ui.label(egui::RichText::new(note).small());
                    }
                }
                if shown == 0 {
                    ui.label(format!(
                        "No {} game in your library has that in its name.",
                        game.platform.label()
                    ));
                }
            }
        }
    }
    if let Some(found) = check {
        state.check_disc(ui.ctx(), &found, game.product_code.clone());
    }
    if let Some(path) = choose {
        state.link(game, &path);
    }
    request
}

fn storage_badge(ui: &mut egui::Ui, storage: Storage) {
    let tone = match storage {
        Storage::Local => StatusTone::Success,
        Storage::Unknown => StatusTone::Pending,
        Storage::Remote => StatusTone::Warning,
    };
    ui.scope(|ui| status_badge(ui, storage.label(), tone))
        .response
        .on_hover_text(storage.explanation());
}

fn check_button(ui: &mut egui::Ui, state: &State, id: i64, storage: Storage) -> bool {
    let label = match storage {
        Storage::Remote => "Check the disc (reads remote storage)",
        Storage::Local | Storage::Unknown => "Check the disc",
    };
    let blocked = state.check_blocked(id, storage);
    action_button(ui, label, ActionStyle::Secondary, blocked.is_none())
        .on_hover_text(format!("{CHECK_HELP} {}", storage.explanation()))
        .on_disabled_hover_text(blocked.unwrap_or_default())
        .clicked()
}

#[allow(clippy::too_many_arguments)]
fn card_save(
    ui: &mut egui::Ui,
    state: &State,
    index: usize,
    idle: bool,
    act: &mut Option<Act>,
    request: &mut Option<Request>,
    repair: &mut Option<(PathBuf, String)>,
    answer: &mut Option<bool>,
) {
    let entry = &state.library.entries[index];
    let EntryKind::CardSave {
        name,
        card_format,
        export_format,
        repairable,
    } = &entry.kind
    else {
        return;
    };
    ui.label(
        egui::RichText::new(entry.title.as_deref().unwrap_or("(no title in the save)")).strong(),
    );
    ui.label(
        egui::RichText::new(format!(
            "{}  ·  {}  ·  {}",
            format_size(Some(entry.size_bytes)),
            entry.internal_modified.clone().map_or_else(
                || format!("card written {}", when(entry.modified_unix)),
                |time| format!("saved {time} (console clock)")
            ),
            name
        ))
        .small(),
    );
    ui.label(
        egui::RichText::new(format!(
            "{}  ·  {}  ·  {}",
            entry.emulator,
            card_format.label(),
            in_home(&entry.source)
        ))
        .small(),
    )
    .on_hover_text(entry.source.display().to_string());
    for note in &entry.notes {
        ui.colored_label(ui.visuals().warn_fg_color, note);
    }
    ui.horizontal_wrapped(|ui| {
        match export_format {
            Some(format) => {
                if action_button(
                    ui,
                    format!("Export .{format}"),
                    ActionStyle::Secondary,
                    idle,
                )
                .clicked()
                {
                    *act = Some(Act::ExportOne(index));
                }
            }
            None => {
                ui.label(
                    egui::RichText::new("This card's saves cannot be exported one by one").small(),
                );
            }
        }
        if action_button(ui, "Copy whole card", ActionStyle::Secondary, idle)
            .on_hover_text("Copies the whole card to the export folder and checks the copy.")
            .clicked()
        {
            *act = Some(Act::ExportWhole(entry.source.clone()));
        }
        if action_button(ui, "Open the card", ActionStyle::Quiet, idle).clicked() {
            *request = Some(Request::OpenCard(entry.source.clone()));
        }
        if *repairable
            && action_button(ui, "Repair this save…", ActionStyle::Primary, idle)
                .on_hover_text(
                    "Makes a repaired copy of the card, checks it and shows what will change. \
                     Nothing is written to the card until you confirm.",
                )
                .clicked()
        {
            *repair = Some((entry.source.clone(), name.clone()));
        }
    });
    if let Some(preview) = &state.restoring
        && preview.backup.source == entry.source
        && preview
            .backup
            .repair
            .as_ref()
            .is_some_and(|repair| &repair.save_name == name)
    {
        *answer = restore_question(ui, preview, idle).or(*answer);
    }
}

fn save_state(ui: &mut egui::Ui, state: &State, index: usize, idle: bool, act: &mut Option<Act>) {
    let entry = &state.library.entries[index];
    let EntryKind::State {
        slot,
        version,
        game_file,
    } = &entry.kind
    else {
        return;
    };
    ui.horizontal_top(|ui| {
        match state.textures.get(&entry.source) {
            Some(Some(texture)) => {
                ui.add(
                    egui::Image::new(texture)
                        .fit_to_exact_size(SHOT)
                        .maintain_aspect_ratio(true)
                        .corner_radius(6)
                        .alt_text(format!("Screenshot stored in {}", slot.label())),
                );
            }
            other => {
                let (rect, _) = ui.allocate_exact_size(SHOT, egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, 6, ui.visuals().faint_bg_color);
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    match other {
                        Some(None) => "No screenshot",
                        _ if state.shots_job.is_some() => "Loading…",
                        _ => "",
                    },
                    egui::FontId::proportional(12.0),
                    ui.visuals().weak_text_color(),
                );
            }
        }
        ui.vertical(|ui| {
            ui.label(egui::RichText::new(slot.label()).strong());
            ui.label(
                egui::RichText::new(format!(
                    "{}  ·  {}  ·  {}{}",
                    entry.emulator,
                    when(entry.modified_unix),
                    format_size(Some(entry.size_bytes)),
                    version.map_or_else(String::new, |version| format!("  ·  format {version}")),
                ))
                .small(),
            );
            ui.label(egui::RichText::new(in_home(&entry.source)).small())
                .on_hover_text(entry.source.display().to_string());
            if let Some(file) = game_file {
                ui.label(egui::RichText::new(format!("Made with {}", file_name(file))).small())
                    .on_hover_text(file.display().to_string());
            }
            ui.horizontal_wrapped(|ui| {
                if action_button(ui, "Back up", ActionStyle::Secondary, idle).clicked() {
                    *act = Some(Act::BackUp(vec![index]));
                }
                if action_button(ui, "Export a copy", ActionStyle::Secondary, idle).clicked() {
                    *act = Some(Act::ExportOne(index));
                }
            });
        });
    });
}

fn cards_tab(ui: &mut egui::Ui, state: &mut State, idle: bool) -> Option<Request> {
    let mut request = None;
    let mut act = None;
    if state.library.cards.is_empty() && idle {
        ui.label("No memory cards were found.");
    }
    for found in &state.library.cards {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong(file_name(&found.path));
                let (label, tone) = match found.health {
                    CardHealth::Healthy => ("Readable", StatusTone::Success),
                    CardHealth::Warnings => ("Read with warnings", StatusTone::Warning),
                    CardHealth::Unreadable => ("Not readable", StatusTone::Blocked),
                };
                status_badge(ui, label, tone);
            });
            ui.label(format!(
                "{}  ·  {}  ·  {}  ·  {}{}",
                found.emulator,
                found.format.label(),
                format_size(Some(found.size_bytes)),
                match found.saves {
                    0 => "no saves".to_string(),
                    1 => "1 save".to_string(),
                    many => format!("{many} saves"),
                },
                found
                    .free_space
                    .as_ref()
                    .map_or_else(String::new, |free| format!("  ·  {free}"))
            ));
            ui.label(egui::RichText::new(in_home(&found.path)).small())
                .on_hover_text(found.path.display().to_string());
            for note in &found.notes {
                ui.colored_label(ui.visuals().warn_fg_color, note);
            }
            ui.horizontal_wrapped(|ui| {
                if action_button(ui, "Back up", ActionStyle::Secondary, idle).clicked() {
                    act = Some(Act::BackUpCard(found.path.clone()));
                }
                if action_button(ui, "Copy whole card", ActionStyle::Secondary, idle).clicked() {
                    act = Some(Act::ExportWhole(found.path.clone()));
                }
                if action_button(ui, "Open the card", ActionStyle::Quiet, idle).clicked() {
                    request = Some(Request::OpenCard(found.path.clone()));
                }
            });
        });
        ui.add_space(4.0);
    }
    if let Some(act) = act {
        state.act(ui.ctx(), act);
    }
    // Looked at again, off this thread, before it is opened.
    if let Some(Request::OpenCard(path)) = request {
        state.open_card(ui.ctx(), path);
        request = None;
    }
    request
}

fn backups_tab(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    card_changes(ui, state, idle);
    if state.kept.card_backups.is_empty() && state.kept.backups.is_empty() {
        ui.label("No backups yet.");
        return;
    }
    let total: u64 = state.kept.card_backups.iter().map(|b| b.size_bytes).sum();
    ui.label(format!(
        "Memory-card backups take {} in all. Every backup was read back and compared with the \
         original when it was made; “Check” does that again. EmuWiz keeps the newest automatic \
         backups of each card under the save-backup setting (three by default) and never \
         removes one you made, a recovery copy still waiting for your decision, or one an Undo \
         still needs (these are marked Protected and do not count towards the three). You can \
         delete any backup; for a protected one you are shown what would be lost first.",
        format_size(Some(total))
    ));
    let mut check_card = None;
    let mut restore_card = None;
    let mut restore_to = None;
    let mut answer = None;
    let mut check_save = None;
    let mut delete = None;
    let mut confirm = state.confirm_delete.clone();
    card(ui, |ui| {
        ui.set_width(ui.available_width());
        for backup in &state.kept.card_backups {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{}  ·  {}  ·  {}  ·  {}  ·  {} save(s)  ·  {}",
                    file_name(&backup.source),
                    backup.kind.label(),
                    when(i64::try_from(backup.created_unix_seconds).ok()),
                    backup.card_kind,
                    backup.save_names.len(),
                    format_size(Some(backup.size_bytes)),
                ))
                .on_hover_text(backup.backup_file.display().to_string());
                let holds = state.kept.holds.get(&backup.backup_file);
                match holds.and_then(|h| h.first()) {
                    Some(hold) => {
                        status_badge(ui, format!("Protected: {}", hold.words()), StatusTone::Info);
                        if action_button(ui, "Delete anyway…", ActionStyle::Destructive, idle)
                            .on_hover_text("Shows what would be lost first")
                            .clicked()
                        {
                            confirm = Some(backup.backup_file.clone());
                        }
                    }
                    None if holds.is_some()
                        && action_button(ui, "Delete…", ActionStyle::Destructive, idle)
                            .clicked() =>
                    {
                        confirm = Some(backup.backup_file.clone());
                    }
                    // Not looked at (a folder EmuWiz does not read): no Delete.
                    None => {}
                }
                if action_button(ui, "Check", ActionStyle::Quiet, idle).clicked() {
                    check_card = Some(backup.clone());
                }
                if action_button(ui, "Restore…", ActionStyle::Quiet, idle)
                    .on_hover_text("Shows what would change first")
                    .clicked()
                {
                    restore_card = Some(backup.clone());
                }
                if action_button(ui, "Restore to…", ActionStyle::Quiet, idle)
                    .on_hover_text("Puts the card in a place you choose")
                    .clicked()
                {
                    restore_to = Some(backup.clone());
                }
            });
            if let Some(preview) = &state.restoring
                && preview.backup.backup_file == backup.backup_file
            {
                answer = restore_question(ui, preview, idle).or(answer);
            }
            if confirm.as_ref() == Some(&backup.backup_file) {
                let held = state
                    .kept
                    .holds
                    .get(&backup.backup_file)
                    .cloned()
                    .unwrap_or_default();
                ui.horizontal_wrapped(|ui| {
                    if held.is_empty() {
                        ui.label(format!(
                            "Delete this backup for good? {} is freed. Your card is not changed.",
                            format_size(Some(backup.size_bytes))
                        ));
                    } else {
                        let mut lost: Vec<&str> = held.iter().map(|h| h.lost()).collect();
                        lost.dedup();
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!(
                                "This backup is protected. If you delete it: {}. {} is freed; \
                                 your card is not changed. This cannot be undone.",
                                lost.join("; "),
                                format_size(Some(backup.size_bytes))
                            ),
                        );
                    }
                    let label = if held.is_empty() {
                        "Delete"
                    } else {
                        "Delete and lose this"
                    };
                    if action_button(ui, label, ActionStyle::Destructive, idle).clicked() {
                        delete = Some((backup.backup_file.clone(), held.clone()));
                        confirm = None;
                    }
                    if action_button(ui, "Cancel", ActionStyle::Quiet, true).clicked() {
                        confirm = None;
                    }
                });
            }
            if let Some(text) = state.checks.get(&backup.record_file()) {
                ui.label(egui::RichText::new(text).small());
            }
        }
        for backup in &state.kept.backups {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{}  ·  {}  ·  {} ({})  ·  {}",
                    backup.title.clone().map_or_else(
                        || file_name(&backup.source),
                        |title| format!("{title}: {}", file_name(&backup.source))
                    ),
                    when(i64::try_from(backup.created_unix_seconds).ok()),
                    backup.what,
                    backup.emulator,
                    format_size(Some(backup.total_bytes())),
                ))
                .on_hover_text(backup.location.display().to_string());
                if action_button(ui, "Check", ActionStyle::Quiet, idle).clicked() {
                    check_save = Some(backup.clone());
                }
            });
            if let Some(text) = state.checks.get(&backup.location) {
                ui.label(egui::RichText::new(text).small());
            }
        }
    });
    state.confirm_delete = confirm;
    if let Some((file, held)) = delete {
        state.act(
            ui.ctx(),
            if held.is_empty() {
                Act::DeleteBackup(file)
            } else {
                Act::DeleteProtected(file, held)
            },
        );
    }
    answer_restore(state, ui.ctx(), answer);
    if let Some(backup) = restore_card {
        state.preview_restore(ui.ctx(), &backup, None);
    }
    if let Some(backup) = restore_to {
        state.preview_restore_to(ui.ctx(), &backup);
    }
    if let Some(backup) = check_card {
        state.check_card_backup(ui.ctx(), &backup);
    }
    if let Some(backup) = check_save {
        state.check_backup(ui.ctx(), &backup);
    }
}

/// Acts on the answer to the restore question shown. Only that preview is
/// used; while other work runs it stays open, as its button is disabled.
pub(super) fn answer_restore(state: &mut State, ctx: &egui::Context, answer: Option<bool>) {
    match answer {
        Some(true) if state.job.is_none() => {
            if let Some(mut preview) = state.restoring.take() {
                // The question named them.
                preview.confirm_folders();
                state.act(ctx, Act::Restore(preview));
            }
        }
        Some(false) => {
            // Said no to a repair: its copy was made for nothing.
            if let Some(preview) = state.restoring.take()
                && preview.backup.repair.is_some()
                && state.job.is_none()
            {
                state.act(ctx, Act::DropRepair(Box::new(preview.backup.clone())));
            }
        }
        _ => {}
    }
}

/// Every folder that will be made, outermost first; the question names them all.
pub(super) fn missing_folders(folders: &[PathBuf]) -> String {
    let names: Vec<String> = folders
        .iter()
        .map(|folder| folder.display().to_string())
        .collect();
    if names.len() == 1 {
        format!(
            "Its folder is missing too and will be created: {}. The drive it was on is connected.",
            names[0]
        )
    } else {
        format!(
            "Its folders are missing too and will be created: {}. The drive they go on is \
             connected.",
            names.join(", ")
        )
    }
}

/// What a repair would do, and the choice; `None` until one is made.
fn repair_question(
    ui: &mut egui::Ui,
    preview: &RestorePreview,
    repair: &CardRepair,
    idle: bool,
) -> Option<bool> {
    let mut answer = None;
    card(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(format!(
            "Repair the save {} so that games can find it again?",
            repair.save_name
        ));
        ui.add(
            egui::Label::new(egui::RichText::new(preview.card.display().to_string()).monospace())
                .wrap(),
        );
        ui.label(format!(
            "Only that save folder's own records change ({} page(s) of the card). Every save on \
             the card, this one too, keeps exactly the files it has: this was checked in the \
             repaired copy.",
            repair.changed_pages
        ));
        ui.label(
            "The card as it is now is backed up and verified first. Undo, under “Card changes”, \
             puts it back while the card has not been used since. Close the emulators first.",
        );
        ui.horizontal_wrapped(|ui| {
            if action_button(ui, "Back up and repair", ActionStyle::Primary, idle).clicked() {
                answer = Some(true);
            }
            if action_button(ui, "Cancel", ActionStyle::Quiet, true).clicked() {
                answer = Some(false);
            }
        });
    });
    answer
}

/// What a restore would do, and the choice; `None` until one is made.
fn restore_question(ui: &mut egui::Ui, preview: &RestorePreview, idle: bool) -> Option<bool> {
    if let Some(repair) = &preview.backup.repair {
        return repair_question(ui, preview, repair, idle);
    }
    let names = |names: &[String]| {
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    };
    let mut answer = None;
    card(ui, |ui| {
        ui.set_width(ui.available_width());
        let creates = preview.creates();
        ui.label(if creates {
            "There is no card at this place now. Put the whole card from this backup there?"
        } else {
            "Restore the whole card to what it was in this backup?"
        });
        ui.add(
            egui::Label::new(egui::RichText::new(preview.card.display().to_string()).monospace())
                .wrap(),
        );
        if !preview.folders_to_make.is_empty() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                missing_folders(&preview.folders_to_make),
            );
        }
        ui.label(format!(
            "Saves on it afterwards: {}",
            names(&preview.saves_after)
        ));
        if preview.card_unreadable {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "The card cannot be read completely now, so what is on it is not listed.",
            );
            if let Some(size) = preview.wrong_size {
                ui.label(format!(
                    "It is {} where the backup is {}.",
                    format_size(Some(size)),
                    format_size(Some(preview.backup.size_bytes))
                ));
            }
        } else if !preview.saves_lost.is_empty() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "Saves on the card now that are not in the backup, and go: {}",
                    names(&preview.saves_lost)
                ),
            );
        }
        ui.label(if creates {
            "Undo takes the card away again while it has not been used since; it keeps the folder, \
             and anything that came later. Nothing that is there now is replaced. Close the \
             emulators first."
        } else {
            "Progress made since the backup is replaced, in every game on this card. The card as \
             it is now is backed up and verified first, and this can be undone while the card has \
             not been used since. Save states are not changed: loading an older state may bring \
             older progress back. Close the emulators first."
        });
        ui.horizontal_wrapped(|ui| {
            let label = match (creates, preview.folders_to_make.is_empty()) {
                (false, _) => "Back up and restore",
                (true, true) => "Put the card there",
                (true, false) => "Create the folder and put the card there",
            };
            if action_button(ui, label, ActionStyle::Primary, idle).clicked() {
                answer = Some(true);
            }
            if action_button(ui, "Cancel", ActionStyle::Quiet, true).clicked() {
                answer = Some(false);
            }
        });
    });
    answer
}

/// Saves Cheat Finder sessions with Keep Progress left waiting, until the
/// player keeps or discards them. Read from disk each time the page looks.
fn recovery_tab(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let mut asked = None;
    if state.kept.recoveries.is_empty() && state.kept.preserved_cards.is_empty() {
        ui.label(
            "No saves from a Cheat Finder session are waiting. When a PCSX2 session with Keep \
             Progress leaves saves it could not match to its game, they appear here.",
        );
    }
    let rows = state.kept.recoveries.clone();
    for row in &rows {
        let choice = state
            .recovery_choices
            .entry(row.listed.record.clone())
            .or_default();
        if let Some(action) = super::super::keep_progress_view::recovery_card(ui, row, choice, idle)
        {
            asked = Some(action);
        }
        ui.add_space(6.0);
    }
    for (folder, why) in &state.kept.preserved_cards {
        card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("A Cheat Finder session card was kept");
            ui.colored_label(ui.visuals().warn_fg_color, why);
            ui.label(
                "Your own card was not changed. The session's card is in this folder, and \
                 EmuWiz never deletes it by itself.",
            );
            ui.label(folder.display().to_string());
            if action_button(ui, "Open Folder", ActionStyle::Quiet, true).clicked() {
                let folder = folder.clone();
                // xdg-open may wait: never on the interface thread.
                std::thread::spawn(move || {
                    let _ = crate::open_folder_in_file_manager(&folder);
                });
            }
        });
        ui.add_space(6.0);
    }
    let kept = state.kept.kept_saves.clone();
    if !kept.is_empty() {
        ui.strong("Saves Keep Progress kept");
    }
    for row in &kept {
        let choice = state.undo_choices.entry(row.record.clone()).or_default();
        if let Some(action) = super::super::keep_progress_view::kept_card(ui, row, choice, idle) {
            asked = Some(action);
        }
        ui.add_space(6.0);
    }
    card_changes(ui, state, idle);
    if let Some(action) = asked {
        state.recovery_choices.clear();
        state.undo_choices.clear();
        state.act(ui.ctx(), Act::Recovery(action));
    }
}

/// Every change made to a card here, with its Undo.
fn card_changes(ui: &mut egui::Ui, state: &mut State, idle: bool) {
    let changes = &state.kept.changes;
    if changes.records.is_empty() && changes.is_complete() {
        return;
    }
    let mut undo = None;
    card(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.strong("Card changes");
        if !changes.is_complete() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "The list of changes could not be read completely.",
            );
        }
        for change in &changes.records {
            let name = change
                .card_path
                .as_deref()
                .map_or_else(|| file_name(&change.path), file_name);
            let status = if let Some(error) = &change.error {
                format!("its record cannot be read: {error}")
            } else if change.undo_available && state.kept.undo_ok.contains(&change.path) {
                "restored from a backup; Undo available".into()
            } else if change.undo_available {
                "restored from a backup; Undo of the whole card is not available, because the \
                 card has changed since (saves made after it). Saves Keep Progress merged can \
                 still be undone one by one under “Cheat Finder saves”."
                    .into()
            } else if change.needs_recovery || change.needs_attention {
                change
                    .detail
                    .clone()
                    .unwrap_or_else(|| "needs a look; nothing is changed by itself".into())
            } else {
                match change.phase {
                    Some(Ps2RestorePhase::Undone) => "undone".into(),
                    _ => "not done; the card was left as it was".into(),
                }
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("{name}  ·  {status}"))
                    .on_hover_text(change.path.display().to_string());
                if change.undo_available
                    && state.kept.undo_ok.contains(&change.path)
                    && action_button(ui, "Undo", ActionStyle::Undo, idle)
                        .on_hover_text("Puts the place back as it was before the restore")
                        .clicked()
                {
                    undo = Some(change.path.clone());
                }
            });
        }
    });
    ui.add_space(6.0);
    if let Some(journal) = undo {
        state.act(ui.ctx(), Act::Undo(journal));
    }
}
