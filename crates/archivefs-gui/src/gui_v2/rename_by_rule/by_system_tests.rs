use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::super::tests::{Fixture, card_frame, click, fixture_with, state_for, text_rect, wait};
use super::super::*;
use super::*;
use archivefs_core::dat::rom_organisation::name_sources::CandidateStatus;

/// One game of each named system, previewed with "_X" taken out of its name.
fn previewed(games: &[(&str, &str)]) -> (Fixture, RuleState, Vec<PathBuf>) {
    let files: Vec<(&str, &str)> = games.iter().map(|(file, _)| ("", *file)).collect();
    let (f, mut listed) = fixture_with(&files, &[]);
    for (game, (_, system)) in listed.iter_mut().zip(games) {
        game.platform = (*system).into();
    }
    let paths = listed.iter().map(|game| game.path.clone()).collect();
    let mut state = state_for(&f);
    state.kind = RuleKind::FindReplace;
    state.find = "_X".into();
    state.start_preview(listed);
    wait(&mut state);
    (f, state, paths)
}

fn words(state: &RuleState) -> String {
    let ctx = egui::Context::default();
    let mut said = String::new();
    for _ in 0..2 {
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, state));
        });
        said.clear();
        for clipped in &output.shapes {
            if let egui::Shape::Text(text) = &clipped.shape {
                said.push_str(text.galley.text());
                said.push('\n');
            }
        }
    }
    said
}

#[test]
fn the_breakdown_counts_what_is_renamed_whatever_the_list_shows() {
    let (_f, mut state, paths) = previewed(&[
        ("a_X.nes", "GameBoy"),
        ("b_X.nes", "AmstradGX4000"),
        ("c_X.nes", "AmstradGX4000"),
        ("d_X.nes", "AmstradGX4000"),
        ("e_X.nes", ""),
        // Nothing to change: not renamed, so not counted.
        ("f.nes", "GameBoy"),
    ]);
    state.excluded.insert(paths[3].clone());
    let game_boy = display_name_for("GameBoy").to_owned();
    let expected = vec![
        ("Amstrad GX4000".to_owned(), 2),
        (game_boy.clone(), 1),
        (NO_SYSTEM.to_owned(), 1),
    ];
    let mut counted = state.ready_by_system();
    counted.sort();
    let mut sorted = expected.clone();
    sorted.sort();
    assert_eq!(counted, sorted);
    let total: usize = counted.iter().map(|(_, files)| files).sum();
    assert_eq!(total, state.ready_count());

    let said = words(&state);
    assert!(said.contains("Games to rename on 3 systems"), "{said}");
    assert!(said.contains("Amstrad GX4000"), "{said}");
    assert!(!said.contains("showing only"), "{said}");

    // The list shows one system: the rename still covers all, and says so.
    state.system = "GameBoy".into();
    assert_eq!(state.ready_by_system().len(), 3);
    let said = words(&state);
    assert!(
        said.contains(&format!("showing only {game_boy}, but every system")),
        "{said}"
    );
}

#[test]
fn one_system_is_one_line() {
    let (_f, state, _) = previewed(&[("a_X.nes", "GameBoy"), ("b_X.nes", "GameBoy")]);
    let said = words(&state);
    assert!(said.contains("System: "), "{said}");
    assert!(!said.contains("systems"), "{said}");
}

fn exists(f: &Fixture, name: &str) -> bool {
    f.root.join("nes").join(name).exists()
}

/// With the list showing one system the first button renames that one only,
/// here with a preview that has to be made again first. The other systems stay
/// prepared, ticks included, and can be renamed next.
#[test]
fn with_one_system_shown_only_that_system_is_renamed_and_the_rest_stays() {
    let (f, mut state, paths) = previewed(&[
        ("a_X.nes", "GameBoy"),
        ("b_X.nes", "AmstradGX4000"),
        ("c_X.nes", "AmstradGX4000"),
        ("d_X.nes", "GameBoy"),
    ]);
    state.excluded.insert(paths[2].clone());
    state.excluded.insert(paths[3].clone());
    let ctx = egui::Context::default();
    let (output, _) = card_frame(&ctx, &mut state, Vec::new());
    assert!(text_rect(&output, "Rename 2 games").is_some(), "no filter");
    assert!(text_rect(&output, "Rename selected system").is_none());

    state.system = "GameBoy".into();
    let (output, _) = card_frame(&ctx, &mut state, Vec::new());
    assert!(text_rect(&output, "Rename all selected systems (2 games)").is_some());
    click(&ctx, &mut state, "Rename selected system (1 game)");
    assert!(state.confirming, "it asks first");
    assert_eq!(state.asked_count(), 1);
    let said = words(&state);
    assert!(said.contains(display_name_for("GameBoy")), "{said}");
    assert!(!said.contains("Amstrad"), "{said}");
    assert!(said.contains("Ready games on other systems: 1."), "{said}");
    assert!(click(&ctx, &mut state, "Yes, rename 1 game").apply);

    // Older than an approval may be: made again, then the same one system.
    state.previewed_at = None;
    state.start_apply();
    wait(&mut state);
    assert!(exists(&f, "a.nes"), "{:?}", state.message);
    assert!(exists(&f, "b_X.nes") && exists(&f, "c_X.nes") && exists(&f, "d_X.nes"));
    let left: Vec<_> = state.rows.iter().map(|row| row.source.clone()).collect();
    assert_eq!(left, [paths[1].clone(), paths[2].clone()]);
    assert_eq!(state.excluded, [paths[2].clone()].into());
    assert!(state.system.is_empty(), "the list shows what is left");
    assert!(state.last_rename_shown(), "its Undo stays in view");
    let message = state.message.clone().unwrap_or_default();
    assert!(message.starts_with("Renamed 1 game"), "{message}");

    // The rest goes on from there, also after its preview expired.
    click(&ctx, &mut state, "Rename 1 game");
    assert!(click(&ctx, &mut state, "Yes, rename 1 game").apply);
    state.previewed_at = None;
    state.start_apply();
    wait(&mut state);
    assert!(exists(&f, "b.nes"), "{:?}", state.message);
    assert!(exists(&f, "c_X.nes"), "left out all along");
    state.start_undo();
    wait(&mut state);
    assert!(exists(&f, "b_X.nes") && exists(&f, "a.nes"));
}

#[test]
fn everything_ticked_is_still_one_press_away_with_one_system_shown() {
    let (f, mut state, _) = previewed(&[("a_X.nes", "GameBoy"), ("b_X.nes", "AmstradGX4000")]);
    state.system = "GameBoy".into();
    let ctx = egui::Context::default();
    // Asked for one system and called off: that choice is not kept.
    click(&ctx, &mut state, "Rename selected system (1 game)");
    click(&ctx, &mut state, "Cancel");
    click(&ctx, &mut state, "Rename all selected systems (2 games)");
    let said = words(&state);
    assert!(said.contains("Games to rename on 2 systems"), "{said}");
    assert!(click(&ctx, &mut state, "Yes, rename 2 games").apply);
    state.start_apply();
    wait(&mut state);
    assert!(exists(&f, "a.nes") && exists(&f, "b.nes"));
    assert!(state.rows.is_empty());
}

/// Showing a system with nothing ready never turns into renaming the others.
#[test]
fn a_shown_system_with_nothing_ready_renames_nothing() {
    let (_f, mut state, _) = previewed(&[("a.nes", "GameBoy"), ("b_X.nes", "AmstradGX4000")]);
    state.system = "GameBoy".into();
    let ctx = egui::Context::default();
    click(&ctx, &mut state, "Rename selected system (0 games)");
    assert!(!state.confirming);
}

#[test]
fn a_playlist_is_of_the_system_of_its_discs() {
    let game = RuleGame {
        path: "/library/psx/Set/disc 1.chd".into(),
        title: "Set".into(),
        platform: "PSX".into(),
    };
    let (_f, state, _) = previewed(&[("a_X.nes", "GameBoy")]);
    let mut row = state.rows[0].clone();
    row.source = "/library/psx/Set/Set.m3u".into();
    let mut platforms = Default::default();
    know_systems_of(&mut platforms, &[game], std::slice::from_ref(&row));
    assert_eq!(platforms.get(&row.source).map(String::as_str), Some("PSX"));
}

/// Two systems in one folder: a playlist there is of neither for certain, so
/// a rename of either one system leaves it alone.
#[test]
fn a_playlist_beside_games_of_two_systems_is_left_out_of_a_one_system_rename() {
    let names = ["a_X.nes", "b_X.nes", "set_X.nes"];
    for order in [["GameBoy", "AmstradGX4000"], ["AmstradGX4000", "GameBoy"]] {
        let (f, mut state, paths) = previewed(&[
            (names[0], order[0]),
            (names[1], order[1]),
            (names[2], "GameBoy"),
        ]);
        // The third row stands for a set: the library has no game at its path.
        state.last_games.truncate(2);
        state.platforms.remove(&paths[2]);
        know_systems_of(&mut state.platforms, &state.last_games, &state.rows);
        assert_eq!(state.platform_of(&paths[2]), "");
        state.rename_only = Some("GameBoy".into());
        assert_eq!(state.asked_count(), 1);
        state.start_apply();
        wait(&mut state);
        let game_boy = order.iter().position(|s| *s == "GameBoy").unwrap();
        assert!(!exists(&f, names[game_boy]), "{:?}", state.message);
        assert!(exists(&f, names[1 - game_boy]) && exists(&f, names[2]));
        let left: Vec<_> = state.rows.iter().map(|row| row.source.clone()).collect();
        assert_eq!(left, [paths[1 - game_boy].clone(), paths[2].clone()]);
    }
}

/// The games at work just before each file moves, during a real rename.
fn at_work_during(f: &Fixture, state: &RuleState, chunk: usize) -> Vec<Vec<PathBuf>> {
    use archivefs_core::dat::rename_apply::gate_pause::hooks::BEFORE_FILE_CHANGE;
    let control = PreviewControl::default();
    let seen: Arc<Mutex<Vec<Vec<PathBuf>>>> = Default::default();
    let (told, now) = (seen.clone(), control.at_work.clone());
    BEFORE_FILE_CHANGE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            told.lock().unwrap().push(now.lock().unwrap().clone());
        }));
    });
    let db = archivefs_core::Database::open_existing(&f.database).unwrap();
    let done = apply_steps(
        &db,
        &state.rows,
        false,
        chunk,
        &f.temp.path().join("journal"),
        &Default::default(),
        &control,
        &std::sync::OnceLock::new(),
    );
    BEFORE_FILE_CHANGE.with(|hook| *hook.borrow_mut() = None);
    assert!(done.iter().all(|(_, result)| result.is_ok()), "{done:?}");
    let mut seen = seen.lock().unwrap().clone();
    seen.dedup();
    seen
}

/// Games written down together are renamed together: every system among them
/// is named, not only the first.
#[test]
fn the_games_being_renamed_are_known_inside_and_between_parts() {
    let games = [("a_X.nes", "GameBoy"), ("b_X.nes", "AmstradGX4000")];
    let (f, state, paths) = previewed(&games);
    assert_eq!(at_work_during(&f, &state, APPLY_CHUNK), [paths]);
    let (f, state, paths) = previewed(&games);
    let seen = at_work_during(&f, &state, 1);
    assert_eq!(seen, [vec![paths[0].clone()], vec![paths[1].clone()]]);
}

#[test]
fn games_that_trade_names_are_all_at_work_together() {
    let (f, mut listed) = fixture_with(&[("", "one.nes"), ("", "two.nes")], &[]);
    listed[1].platform = "GameBoy".into();
    let mut state = state_for(&f);
    state.kind = RuleKind::Catalogue;
    for (game, name) in listed.iter().zip(["two", "one"]) {
        state.overrides.insert(
            game.path.clone(),
            NameSource::Candidate(CandidateName {
                stem: name.into(),
                label: "catalogue Redump".into(),
                status: CandidateStatus::Applicable,
                audited: None,
                disc_tracks: Vec::new(),
            }),
        );
    }
    let mut both: Vec<PathBuf> = listed.iter().map(|game| game.path.clone()).collect();
    both.sort();
    state.start_preview(listed);
    wait(&mut state);
    let seen = at_work_during(&f, &state, APPLY_CHUNK);
    assert!(!seen.is_empty());
    for mut games in seen {
        games.sort();
        assert_eq!(games, both);
    }
}

#[test]
fn the_system_at_work_is_named_as_people_know_it() {
    let mut state = RuleState::default();
    assert_eq!(state.systems_at_work(), None, "nothing runs");
    let control = Arc::new(PreviewControl::default());
    state.apply_control = Some(control.clone());
    assert_eq!(state.systems_at_work(), None, "not begun");
    let known = ["AmstradGX4000", "GameBoy", "NES", "SNES", "GameBoy"];
    let paths: Vec<PathBuf> = (0..known.len())
        .map(|n| PathBuf::from(format!("/library/{n}")))
        .collect();
    for (path, system) in paths.iter().zip(known) {
        state.platforms.insert(path.clone(), system.into());
    }
    control.set_at_work(&paths[..1]);
    assert_eq!(state.systems_at_work().as_deref(), Some("Amstrad GX4000"));
    control.set_at_work(&paths);
    let many = state.systems_at_work().unwrap();
    assert!(many.ends_with(" and 1 more"), "{many}");
    control.set_at_work(&[]);
    assert_eq!(state.systems_at_work(), None, "that part is over");
}

/// Another system cannot take the place of the games being renamed.
#[test]
fn no_other_games_can_be_chosen_while_a_rename_runs() {
    let ctx = egui::Context::default();
    let mut app = crate::gui_v2::tests::fixture(&ctx);
    app.library = Arc::new(crate::gui_v2::library::Library::new(vec![
        crate::gui_v2::tests::archive(1, "Alpha", Some("SNES")),
        crate::gui_v2::tests::archive(2, "Beta", Some("NES")),
    ]));
    app.rename_from_platform("SNES");
    let before = app.canonical_organisation.scope().cloned();
    assert!(before.is_some());
    let (_sender, receiver) = std::sync::mpsc::channel();
    app.rename_rule.applying = Some(receiver);
    app.rename_from_platform("NES");
    assert_eq!(app.canonical_organisation.scope(), before.as_ref());
    assert!(app.library_selection.notice.is_some(), "and it says why");
    app.rename_rule.applying = None;
    app.rename_from_platform("NES");
    assert_ne!(app.canonical_organisation.scope(), before.as_ref());
}

/// What an earlier rename did is not in the way of the one that runs.
#[test]
fn a_running_rename_names_its_system_and_hides_the_earlier_result() {
    let (_f, mut state, paths) = previewed(&[("a_X.nes", "GameBoy")]);
    state.last_transaction = vec!["t1".into()];
    state.last_rename_words = "3 games on NES".into();
    let ctx = egui::Context::default();
    let (output, _) = card_frame(&ctx, &mut state, Vec::new());
    assert!(text_rect(&output, "Undo this rename").is_some());
    let (_sender, receiver) = std::sync::mpsc::channel();
    state.applying = Some(receiver);
    state.apply_total = 1;
    let control = Arc::new(PreviewControl::default());
    control.set_at_work(&paths);
    state.apply_control = Some(control);
    let (output, _) = card_frame(&ctx, &mut state, Vec::new());
    assert!(text_rect(&output, "Undo this rename").is_none());
    let now = format!("Now renaming: {}", display_name_for("GameBoy"));
    assert!(text_rect(&output, &now).is_some());
}
