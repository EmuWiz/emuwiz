use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::super::tests::{Fixture, fixture_with, state_for, wait};
use super::super::*;
use super::*;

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
    assert!(said.contains("Files to rename on 3 systems"), "{said}");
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

/// The games at work just before each file moves, during a real rename.
fn at_work_during(f: &Fixture, state: &RuleState) -> Vec<Vec<PathBuf>> {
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
        APPLY_CHUNK,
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

#[test]
fn the_game_being_renamed_is_known_inside_one_part() {
    let (f, state, paths) = previewed(&[("a_X.nes", "GameBoy"), ("b_X.nes", "AmstradGX4000")]);
    let seen = at_work_during(&f, &state);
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
    let seen = at_work_during(&f, &state);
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
