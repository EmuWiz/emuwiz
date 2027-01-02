use super::*;
use crate::gui_v2::backend::Preferences;
use crate::gui_v2::library::Filter;
use crate::gui_v2::tests::{archive, fixture, frame, text, text_bounds, text_pos};
use archivefs_core::catalogue_health::{FolderFinding, FolderState};
use archivefs_core::dat::model::DatGameEntry;
use archivefs_core::editions::Catalogue;

const SIZE: [f32; 2] = [1280.0, 800.0];
const EUROPE: &str = "Zed (Europe)";
const USA: &str = "Zed (USA)";
const JAPAN: &str = "Biozed (Japan) (Ja)";

/// 1 Europe (preferred), 2 USA, 3 Japan: one verified family. 4 another game.
/// 5 and 6: unverified, alike by name only.
fn library() -> Library {
    let names = [
        EUROPE,
        USA,
        JAPAN,
        "Alpha (USA)",
        "Yak (USA)",
        "Yak (Japan)",
    ];
    let mut library = Library::new(
        names
            .iter()
            .enumerate()
            .map(|(at, name)| archive(at as i64 + 1, name, Some("SNES")))
            .collect(),
    );
    library.edition_sources = Some(Arc::new(Sources {
        verified: (1..=3)
            .map(|id| {
                (
                    id,
                    vec![VerifiedEntry {
                        source_id: "c".into(),
                        game_name: names[id as usize - 1].into(),
                        rom_name: None,
                        sha1: Some(format!("{id:040}")),
                    }],
                )
            })
            .collect(),
        ..Sources::default()
    }));
    library
}

fn evidence() -> Evidence {
    let entry = |name: &str, parent: Option<&str>| DatGameEntry {
        name: name.into(),
        clone_of: parent.map(str::to_string),
        ..DatGameEntry::default()
    };
    Evidence {
        catalogues: HashMap::from([(
            "c".to_string(),
            Catalogue::from_games(
                "Test Catalogue".into(),
                &[
                    entry(EUROPE, None),
                    entry(USA, Some(EUROPE)),
                    entry(JAPAN, Some(EUROPE)),
                ],
            ),
        )]),
        ..Evidence::default()
    }
}

fn install(app: &mut App, view: ViewPreferences) {
    app.one_per_game.view = view;
    let sources = app.library.edition_sources.clone().unwrap();
    let path = app.one_per_game.settings_path();
    app.one_per_game.built = Some(
        build(
            &app.library,
            sources,
            Some(Arc::new(evidence())),
            view.options(),
            view.across_systems,
            path,
            &app.one_per_game.session.clone(),
            &AtomicBool::new(false),
        )
        .unwrap(),
    );
    app.one_per_game.current = app.library.edition_sources.clone();
    app.one_per_game.version += 1;
}

fn app_at(context: &egui::Context, settings: &std::path::Path, view: ViewPreferences) -> App {
    let mut app = fixture(context);
    app.simple.enabled = true;
    app.library = Arc::new(library());
    app.loaded = true;
    app.router.current = Route::BrowsePlay;
    // These tests are about the View choices themselves: a window this size
    // keeps them under the collapsed filters panel, so open it (the panel's own
    // behaviour is tested in blue_home_library).
    app.browse_play.filters_open = true;
    app.one_per_game.settings = Some(Ok(settings.to_path_buf()));
    install(&mut app, view);
    app
}

const ALL_GAMES: ViewPreferences = ViewPreferences {
    enabled: false,
    ..ON
};

const ON: ViewPreferences = ViewPreferences {
    enabled: true,
    suggested: false,
    prefer_english_translations: false,
    across_systems: false,
};

fn rows(app: &mut App, context: &egui::Context) -> Vec<i64> {
    let base = app.browse_play_indices();
    let rows = app.one_per_game_rows(context, base);
    rows.iter()
        .map(|at| app.library.games[*at].archive.id)
        .collect()
}

fn settle(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while app.one_per_game.busy() {
        assert!(std::time::Instant::now() < deadline);
        let library = app.library.clone();
        app.one_per_game.poll(&library);
        std::thread::yield_now();
    }
}

fn press(context: &egui::Context, app: &mut App, label: &str) {
    context.style_mut(|style| style.animation_time = 0.0);
    frame(context, app, SIZE);
    let layout = frame(context, app, SIZE);
    let point = text_bounds(&layout, label)
        .first()
        .unwrap_or_else(|| panic!("{label} not shown: {:?}", text(&layout)))
        .center();
    for pressed in [true, false] {
        let _ = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SIZE.into())),
                events: vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |context| {
                app.show(context);
            },
        );
    }
}

#[test]
fn all_games_lists_exactly_what_it_did() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    // A fresh start lists every game; nothing is grouped unasked.
    assert_eq!(ViewPreferences::default(), ALL_GAMES);
    assert_eq!(
        crate::gui_v2::one_per_game::State::default().view,
        ALL_GAMES
    );
    let mut app = app_at(&context, &folder.path().join("p.json"), ALL_GAMES);
    let base = app.browse_play_indices();
    let shown = app.one_per_game_rows(&context, base.clone());
    assert!(Arc::ptr_eq(&base, &shown));
    assert_eq!(shown.len(), 6);
    let layout = frame(&context, &mut app, SIZE);
    assert!(text_pos(&layout, "One per Game").is_some());
    assert!(text_pos(&layout, "versions").is_none());
}

#[test]
fn one_row_per_game_and_every_version_one_click_away() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let mut app = app_at(&context, &folder.path().join("p.json"), ON);
    let mut ids = rows(&mut app, &context);
    ids.sort();
    assert_eq!(ids, [1, 4, 5, 6], "suggested groups are off");
    press(&context, &mut app, "3 versions +");
    let mut ids = rows(&mut app, &context);
    let lead = ids.iter().position(|id| *id == 1).unwrap();
    let mut beside = ids[lead + 1..lead + 3].to_vec();
    beside.sort();
    assert_eq!(beside, [2, 3], "the other versions follow their game");
    ids.sort();
    assert_eq!(ids, [1, 2, 3, 4, 5, 6]);
    press(&context, &mut app, "3 versions –");
    assert_eq!(rows(&mut app, &context).len(), 4);
    // Both layouts draw it.
    app.filter.list = true;
    let tall = [1280.0, 1200.0];
    frame(&context, &mut app, tall);
    let layout = frame(&context, &mut app, tall);
    assert!(
        text_pos(&layout, "3 versions +").is_some(),
        "{:?}",
        text(&layout)
    );
}

#[test]
fn search_finds_a_game_by_any_of_its_versions() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let mut app = app_at(&context, &folder.path().join("p.json"), ON);
    app.filter.search = "biozed".into();
    assert_eq!(rows(&mut app, &context), [3]);
    app.filter.search = "zed".into();
    assert_eq!(rows(&mut app, &context), [1]);
    // A second search never loses what expanding shows.
    let index = app.one_per_game.index().unwrap().clone();
    app.one_per_game.toggle_expanded(index.work(1).unwrap());
    app.filter.search = "biozed".into();
    let mut ids = rows(&mut app, &context);
    ids.sort();
    assert_eq!(ids, [1, 2, 3]);
}

#[test]
fn the_projection_keeps_every_game_reachable_and_never_repeats_one() {
    let library = library();
    let sources = library.edition_sources.clone().unwrap();
    for suggested in [false, true] {
        let options = Options {
            suggested,
            ..Options::default()
        };
        let index = build_index(&inputs(&library, &sources), &evidence(), options, &[]);
        let base = library.filter(&Filter::default());
        let all: HashSet<i64> = index.works.iter().map(work_key).collect();
        let (shown, _) = project(&base, &library, &index, &HashSet::new());
        assert_eq!(shown.len(), if suggested { 3 } else { 4 });
        let (mut shown, _) = project(&base, &library, &index, &all);
        shown.sort();
        let mut every = base;
        every.sort();
        assert_eq!(shown, every);
    }
}

#[test]
fn a_choice_is_saved_shown_reset_and_survives_a_restart() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let settings = folder.path().join("edition_preferences.json");
    let mut app = app_at(&context, &settings, ON);
    let index = app.one_per_game.index().unwrap().clone();
    let work = index.work(1).unwrap();
    let japan = work.edition_of(3).unwrap();
    let (work, edition) = preferences::pin_for(work, japan).unwrap();
    app.one_per_game
        .change_pin(work.clone(), Some(edition), &context);
    settle(&mut app);
    assert_eq!(
        rows(&mut app, &context)
            .iter()
            .filter(|id| **id <= 3)
            .collect::<Vec<_>>(),
        [&3]
    );
    let layout = frame(&context, &mut app, SIZE);
    assert!(text_pos(&layout, "Chosen · 3 versions +").is_some());
    // A restart.
    let mut again = app_at(&context, &settings, ON);
    assert!(rows(&mut again, &context).contains(&3));
    again.one_per_game.change_pin(work, None, &context);
    settle(&mut again);
    assert!(rows(&mut again, &context).contains(&1));
    assert!(!rows(&mut again, &context).contains(&3));
}

#[test]
fn an_unreadable_settings_file_is_said_and_left_alone() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let settings = folder.path().join("edition_preferences.json");
    std::fs::write(&settings, "{broken").unwrap();
    let mut app = app_at(&context, &settings, ON);
    let layout = frame(&context, &mut app, SIZE);
    let shown = text(&layout).join(" ");
    assert!(shown.contains("could not be read"), "{shown}");
    let index = app.one_per_game.index().unwrap().clone();
    let (work, edition) = preferences::pin_for(index.work(1).unwrap(), 0).unwrap();
    app.one_per_game.change_pin(work, Some(edition), &context);
    settle(&mut app);
    assert!(app.one_per_game.message.is_some());
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{broken");
}

#[test]
fn suggested_choices_last_for_the_session_and_write_nothing() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let settings = folder.path().join("edition_preferences.json");
    let view = ViewPreferences {
        suggested: true,
        ..ON
    };
    let mut app = app_at(&context, &settings, view);
    let at = app.one_per_game.index().unwrap().work_index(6).unwrap();
    assert!(rows(&mut app, &context).contains(&5));
    let layout = frame(&context, &mut app, SIZE);
    assert!(text_pos(&layout, "Suggested · 2 versions +").is_some());
    app.one_per_game.change_session(at, Some(6), &context);
    settle(&mut app);
    assert!(rows(&mut app, &context).contains(&6));
    assert!(!rows(&mut app, &context).contains(&5));
    app.one_per_game.change_session(at, None, &context);
    settle(&mut app);
    assert!(rows(&mut app, &context).contains(&5));
    assert!(!settings.exists());
}

#[test]
fn game_details_lists_every_version_with_its_evidence_in_every_mode() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    for view in [ALL_GAMES, ON] {
        let mut app = app_at(&context, &folder.path().join("p.json"), view);
        let game = app.library.game(2).unwrap().clone();
        let mut strings = Vec::new();
        let output = context.run(egui::RawInput::default(), |context| {
            #[allow(deprecated)]
            egui::CentralPanel::default().show(context, |ui| app.editions_panel(ui, &game));
        });
        strings.extend(text(&output));
        let all = strings.join("\n");
        for wanted in [
            "Versions: 3 in 3 files",
            "linked as one game by the catalogue Test Catalogue",
            EUROPE,
            USA,
            JAPAN,
            "Language not stated",
            "Verified against its catalogue",
            "Shown first because of its region: Europe.",
            "Not shown first: another language",
            "Choose this version",
        ] {
            assert!(all.contains(wanted), "{wanted}: {all}");
        }
        assert!(!all.contains("English"), "{all}");
    }
}

#[test]
fn favourites_and_big_picture_list_exact_files() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let mut app = app_at(&context, &folder.path().join("p.json"), ON);
    // Big Picture and collections read this list, not the projection.
    assert_eq!(app.browse_play_indices().len(), 6);
}

#[test]
fn the_view_is_remembered_and_settings_without_one_start_one_per_game() {
    let mut saved = Preferences::default();
    let text = serde_json::to_string(&saved).unwrap();
    assert!(!text.contains("one_per_game"));
    for view in [
        ALL_GAMES,
        ON,
        ViewPreferences {
            suggested: true,
            ..ON
        },
    ] {
        saved.one_per_game = view;
        let text = serde_json::to_string(&saved).unwrap();
        let back: Preferences = serde_json::from_str(&text).unwrap();
        assert_eq!(back.one_per_game, view);
    }
    let back: Preferences = serde_json::from_str("{}").unwrap();
    assert_eq!(back.one_per_game, ALL_GAMES);
    let back: Preferences = serde_json::from_str(r#"{"one_per_game":{"later":1}}"#).unwrap();
    assert_eq!(back.one_per_game, ViewPreferences::default());
}

#[test]
fn counts_add_up_and_keep_evidence_apart() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let mut app = app_at(&context, &folder.path().join("p.json"), ON);
    let index = app.one_per_game.index().unwrap().clone();
    let counts = &index.systems["SNES"];
    assert_eq!((counts.files, counts.rows), (6, 4));
    assert_eq!(counts.grouped[&FileEvidence::Verified], 3);
    assert_eq!(counts.alone.values().sum::<usize>(), 3);
    app.one_per_game.counts_open = true;
    frame(&context, &mut app, SIZE);
    let layout = frame(&context, &mut app, SIZE);
    for heading in [
        "Catalogue families",
        "Verified files",
        "Arcade sets",
        "By name",
    ] {
        assert!(text_pos(&layout, heading).is_some(), "{heading}");
    }
    press(&context, &mut app, "Close");
    assert!(!app.one_per_game.counts_open);
}

#[test]
fn an_arcade_set_shows_the_catalogue_and_the_installed_mame_apart() {
    use archivefs_core::editions::arcade::ArcadeCheck;
    use archivefs_core::editions::{ArcadeSet, ArcadeSetFile};
    let library = Library::new(
        (1..=2)
            .map(|id| archive(id, &format!("set{id}"), Some("Arcade")))
            .collect(),
    );
    let mut evidence = Evidence::default();
    for (id, description, parent) in [(1, "Zed (Japan)", None), (2, "Zed (World)", Some("zed1"))] {
        let set_name = format!("zed{id}");
        evidence.arcade_sets.insert(
            set_name.clone(),
            ArcadeSet {
                description: Some(description.into()),
                clone_of: parent.map(str::to_string),
                is_game: true,
                mame_version: "0.174".into(),
                ..ArcadeSet::default()
            },
        );
        evidence.arcade_files.insert(
            id,
            ArcadeSetFile {
                set_name,
                complete: true,
                dependencies: Some(true),
            },
        );
    }
    let sources = Sources::default();
    let panel = |evidence: &Evidence| {
        let index = build_index(
            &inputs(&library, &sources),
            evidence,
            Options::default(),
            &[],
        );
        let work = &index.works[0];
        let edition = &work.editions[work.shown()[0]];
        (edition.name.clone(), arcade_text(evidence, edition))
    };
    let (name, text) = panel(&evidence);
    assert!(name.contains("World"), "{name}");
    assert!(text.contains("MAME 0.174 catalogue: every file of the set is here."));
    assert!(text.contains("Installed MAME: not checked."), "{text}");
    evidence.installed_mame = Some("0.264".into());
    evidence.arcade_checks.insert(
        2,
        ArcadeCheck {
            known: true,
            runnable: true,
            uses: ["zed1".to_string()].into(),
            ..ArcadeCheck::default()
        },
    );
    let (name, text) = panel(&evidence);
    assert!(name.contains("World"));
    for wanted in [
        "Installed MAME 0.264: the files it needs were found. EmuWiz has not started it.",
        "Also needs files from: zed1. Keep those sets.",
    ] {
        assert!(text.contains(wanted), "{text}");
    }
    assert!(!text.to_lowercase().contains("verified"));
    evidence.arcade_checks.insert(
        1,
        ArcadeCheck {
            known: true,
            runnable: true,
            ..ArcadeCheck::default()
        },
    );
    evidence.arcade_checks.insert(2, ArcadeCheck::default());
    assert!(
        panel(&evidence).0.contains("Japan"),
        "a set this MAME does not know is not shown first"
    );
}

#[test]
fn a_disproved_match_leaves_one_per_game_at_once() {
    let folder = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = app_at(&context, &folder.path().join("editions.json"), ON);
    assert!(app.one_per_game.index().is_some());
    app.forget_edition_match(4);
    assert!(app.one_per_game.index().is_some(), "nothing to forget");
    Arc::make_mut(&mut app.library)
        .games
        .iter_mut()
        .find(|game| game.archive.id == 1)
        .unwrap()
        .mark_dat_exact(Some("Test Catalogue"));
    let stale = crate::gui_v2::game_verification_guidance::explain(
        app.library.game(1).unwrap(),
        true,
        true,
        1,
        archivefs_core::dat::library_identity_summary::DatProvenanceFreshness::Stale,
        Ok(&[]),
        None,
    );
    app.review.verification_guidance.set_result(1, stale);
    app.forget_disproved_dat_match(1);
    assert!(app.library.game(1).unwrap().dat_exact.is_none());
    assert!(
        app.one_per_game.index().is_none(),
        "the old index is not shown"
    );
    assert!(
        !app.library
            .edition_sources
            .as_ref()
            .unwrap()
            .verified
            .contains_key(&1)
    );
    install(&mut app, ON);
    let index = app.one_per_game.index().unwrap();
    assert!(index.work(1).is_none());
    assert_eq!(index.work(2).unwrap().file_count(), 2);
}

#[test]
fn turning_the_view_off_or_reloading_stops_the_work_without_failing_it() {
    let folder = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = app_at(&context, &folder.path().join("editions.json"), ON);
    let old = app.library.edition_sources.clone().unwrap();
    let work = |app: &mut App| {
        let (sender, receiver) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        app.one_per_game.job = Some(Job {
            receiver,
            cancel: cancel.clone(),
            sources: Some(old.clone()),
        });
        (sender, cancel)
    };
    let (_sender, cancel) = work(&mut app);
    app.one_per_game.view.enabled = false;
    rows(&mut app, &context);
    assert!(cancel.load(Ordering::Relaxed));
    app.one_per_game.view.enabled = true;
    let (sender, cancel) = work(&mut app);
    app.library = Arc::new(library());
    rows(&mut app, &context);
    assert!(cancel.load(Ordering::Relaxed));
    assert!(app.one_per_game.index().is_none());
    sender
        .send(Outcome::Built(Box::new(Err("stopped".into()))))
        .unwrap();
    let library = app.library.clone();
    app.one_per_game.poll(&library);
    assert!(!app.one_per_game.busy() && app.one_per_game.failed.is_none());
}

fn with_missing(app: &mut App, ids: &[i64], away: &[std::path::PathBuf]) {
    let sources = app.library.edition_sources.clone();
    let mut library = library();
    library.edition_sources = sources;
    for id in ids {
        let at = library.by_id[id];
        library.games[at].archive.last_verified_missing_at = Some("2026-11-19".into());
        library.games[at].attention = true;
    }
    library.set_storage(
        &away
            .iter()
            .map(|folder| FolderFinding {
                folder: folder.clone(),
                state: FolderState::Away,
            })
            .collect::<Vec<_>>(),
    );
    app.library = Arc::new(library);
    let view = app.one_per_game.view;
    install(app, view);
}

#[test]
fn missing_games_are_hidden_until_asked_for_and_never_shown_first() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let mut app = app_at(&context, &folder.path().join("p.json"), ON);
    with_missing(&mut app, &[1, 4], &[]);
    let mut ids = rows(&mut app, &context);
    ids.sort();
    assert_eq!(
        ids,
        [2, 5, 6],
        "the preferred version is missing, so another leads"
    );
    let layout = frame(&context, &mut app, SIZE);
    assert!(text_pos(&layout, "2 missing games hidden in all systems").is_some());
    press(&context, &mut app, "Show missing games");
    let mut ids = rows(&mut app, &context);
    ids.sort();
    assert_eq!(ids, [2, 4, 5, 6]);
    // Every game list keeps its records, and All Games hides them too.
    app.one_per_game.view.enabled = false;
    assert_eq!(app.browse_play_indices().len(), 6);
    app.filter.show_missing = false;
    assert_eq!(app.browse_play_indices().len(), 4);
    app.filter.readiness = crate::gui_v2::library::ReadinessFilter::NeedsAttention;
    assert!(app.filter.shows_missing());
    let mut attention: Vec<i64> = app
        .library
        .filter(&app.filter)
        .iter()
        .map(|at| app.library.games[*at].archive.id)
        .collect();
    attention.sort();
    assert_eq!(attention, [1, 4], "Needs attention still lists them");
    // A saved view without the choice hides them; the choice is kept when made.
    let saved = serde_json::to_string(&Filter::default()).unwrap();
    assert!(!saved.contains("show_missing"));
    let shown = serde_json::to_string(&Filter {
        show_missing: true,
        ..Filter::default()
    })
    .unwrap();
    assert!(serde_json::from_str::<Filter>(&shown).unwrap().show_missing);
}

#[test]
fn games_on_storage_that_is_away_are_not_hidden_as_missing() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let mut app = app_at(&context, &folder.path().join("p.json"), ALL_GAMES);
    with_missing(&mut app, &[1, 4], &[]);
    assert_eq!(app.library.filter(&Filter::default()).len(), 4);
    let path = app.library.game(1).unwrap().archive.absolute_path.clone();
    with_missing(&mut app, &[1, 4], &[path]);
    assert_eq!(app.library.filter(&Filter::default()).len(), 5);
    with_missing(&mut app, &[1, 4], &["/".into()]);
    assert_eq!(app.library.filter(&Filter::default()).len(), 6);
    assert!(app.library.known_missing.is_empty());
    assert_eq!(app.library.unavailable.values().sum::<usize>(), 6);
    let game = app.library.game(1).unwrap();
    assert_eq!(game.not_here(), Some("Storage not connected"));
    // There, but not shown to be the recorded storage: only a marked file is
    // not available; nothing is called missing, and what is there is used.
    let mut library = library();
    let at = library.by_id[&1];
    library.games[at].archive.last_verified_missing_at = Some("2026-11-19".into());
    library.set_storage(&[FolderFinding {
        folder: "/".into(),
        state: FolderState::NotConfirmed,
    }]);
    assert_eq!(library.games[at].not_here(), Some("Storage not confirmed"));
    assert!(!library.games[at].known_missing());
    assert_eq!(library.game(2).unwrap().not_here(), None);
    assert_eq!(library.filter(&Filter::default()).len(), 6);
    // Away wins over not confirmed, whatever the order.
    let away = [FolderState::NotConfirmed, FolderState::NotResponding].map(|state| FolderFinding {
        folder: "/".into(),
        state,
    });
    library.set_storage(&away);
    let words = "Storage not responding";
    assert_eq!(library.game(2).unwrap().not_here(), Some(words));
}

#[test]
fn the_versions_button_is_reached_and_pressed_with_the_keyboard() {
    for list in [false, true] {
        let context = egui::Context::default();
        let folder = tempfile::tempdir().unwrap();
        let mut app = app_at(&context, &folder.path().join("p.json"), ON);
        app.filter.list = list;
        frame(&context, &mut app, SIZE);
        app.browse_play.focus_game = Some(1);
        frame(&context, &mut app, SIZE);
        frame(&context, &mut app, SIZE);
        let key = |app: &mut App, key: egui::Key| {
            for pressed in [true, false] {
                let _ = context.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SIZE.into())),
                        events: vec![egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        }],
                        ..Default::default()
                    },
                    |context| app.show(context),
                );
            }
        };
        // Card, then its star and its versions button, in either order.
        let opened = (1..=2).any(|_| {
            key(&mut app, egui::Key::Tab);
            let focused = app.browse_play.focused_card.map(|(_, game)| game);
            assert_eq!(focused, Some(1), "focus stays on the same card");
            // Only a focused versions button is pressed; the star is left alone.
            let id = app.browse_play.focused_card.unwrap().0;
            if Some(id) != app.one_per_game.badge_focus {
                return false;
            }
            key(&mut app, egui::Key::Space);
            rows(&mut app, &context).len() == 6
        });
        assert!(opened, "list {list}");
    }
}

#[test]
fn a_fresh_start_opens_one_per_game_and_a_choice_is_restored() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let mut app = app_at(&context, &folder.path().join("p.json"), ON);
    let mut ids = rows(&mut app, &context);
    ids.sort();
    assert_eq!(ids, [1, 4, 5, 6], "verified groups only");
    press(&context, &mut app, "All Games");
    assert_eq!(rows(&mut app, &context).len(), 6);
    let text = serde_json::to_string(&app.saved_preferences()).unwrap();
    let mut again = app_at(&context, &folder.path().join("p.json"), ON);
    again.restore_preferences(serde_json::from_str(&text).unwrap());
    assert_eq!(rows(&mut again, &context).len(), 6);
    // A choice made before settings finish loading stands.
    let mut early = app_at(&context, &folder.path().join("p.json"), ON);
    press(&context, &mut early, "All Games");
    early.restore_preferences(Preferences::default());
    assert!(!early.one_per_game.view.enabled);
}

#[test]
fn neither_a_search_nor_a_session_choice_puts_a_missing_file_first() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let mut app = app_at(&context, &folder.path().join("p.json"), ON);
    app.filter.show_missing = true;
    // 1 Europe is preferred but missing; a search both match lists 2.
    with_missing(&mut app, &[1], &[]);
    app.filter.search = "zed".into();
    assert_eq!(rows(&mut app, &context), [2]);
    app.filter.search = "zed europe".into();
    assert_eq!(
        rows(&mut app, &context),
        [1],
        "the only match is still found"
    );
    // 3 Japan also missing: the fallback takes the one that is there.
    with_missing(&mut app, &[1, 3], &[]);
    app.filter.search = String::new();
    assert!(rows(&mut app, &context).contains(&2));
    let mut app = app_at(
        &context,
        &folder.path().join("p.json"),
        ViewPreferences {
            suggested: true,
            ..ON
        },
    );
    app.one_per_game.session.insert(5);
    with_missing(&mut app, &[5], &[]);
    let work = app.one_per_game.index().unwrap().work(5).unwrap();
    assert_eq!(work.chosen, None);
    app.filter.show_missing = true;
    assert!(rows(&mut app, &context).contains(&6));
}

/// One game on two discs is one card that says so: "2 discs", not
/// "Suggested" or "2 files".
#[test]
fn a_disc_set_card_says_how_many_discs_it_has() {
    use archivefs_core::editions::{Evidence, GameInput, Options, build_index};
    let disc = |id: i64, stem: &str| GameInput {
        id,
        file_stem: stem.into(),
        path: format!("/games/{stem}.chd").into(),
        platform: Some("PSX".into()),
        missing: false,
        unavailable: false,
        size: None,
        virtual_path: false,
        verified: Vec::new(),
        verified_serials: Vec::new(),
        release_qualifiers: Vec::new(),
    };
    let games = [
        disc(2, "In Cold Blood (USA) (Disc 2)"),
        disc(1, "In Cold Blood (USA) (Disc 1)"),
    ];
    let index = build_index(&games, &Evidence::default(), Options::default(), &[]);
    assert_eq!(index.works.len(), 1);
    assert_eq!(badge_text(&index.works[0], false), "2 discs +");
}

#[test]
fn same_serial_wording_never_claims_a_revision_or_completeness() {
    use archivefs_core::editions::Work;
    use archivefs_core::playing_library::one_per_game::Election;
    let mut work = Work {
        kind: WorkKind::SameSerial,
        platform: "PSX".into(),
        title: "Game".into(),
        work_ref: None,
        editions: Vec::new(),
        election: Election {
            winners: Vec::new(),
            decided_by: None,
            ruled_out_by: Vec::new(),
        },
        chosen: None,
        revision_unverified: true,
        completeness_unknown: true,
    };
    assert!(badge_text(&work, false).starts_with("Same serial — revision not verified · "));
    work.chosen = Some(0);
    assert!(
        badge_text(&work, false).contains("Same serial — revision not verified · "),
        "the label stays when a version is chosen"
    );
    work.revision_unverified = false;
    let badge = badge_text(&work, false);
    assert!(badge.contains("Same serial · ") && !badge.contains("not verified"));
    assert_eq!(
        completeness_note(&work),
        Some("Playable — disc completeness unknown")
    );
    // B21: every file checked against a catalogue entry: that entry is the
    // evidence, so completeness is not called unknown.
    work.completeness_unknown = false;
    assert_eq!(completeness_note(&work), None);
    work.completeness_unknown = true;
    work.kind = WorkKind::Catalogue;
    assert_eq!(completeness_note(&work), None);
}

/// Grouping across systems: off by default; once on, a confirmed group shows
/// one row, on its preferred system, and its other systems follow it when
/// opened. Nothing is grouped without a confirmation.
#[test]
fn a_game_on_two_systems_is_one_row_once_confirmed_and_both_stay_reachable() {
    use archivefs_core::editions::systems::{self as core_systems, NewGroup, RommFile, RommMatch};
    assert!(!ViewPreferences::default().across_systems, "off by default");
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let settings = folder.path().join("p.json");
    let mut app = fixture(&context);
    app.simple.enabled = true;
    let mut lib = library();
    let mut games: Vec<_> = lib.games.iter().map(|game| game.archive.clone()).collect();
    games.push(archive(7, "Zed (USA)", Some("Mega Drive")));
    let sources = lib.edition_sources.take();
    let mut lib = Library::new(games);
    lib.edition_sources = sources;
    app.library = Arc::new(lib);
    app.loaded = true;
    app.router.current = Route::BrowsePlay;
    app.one_per_game.settings = Some(Ok(settings.clone()));
    let across = ViewPreferences {
        across_systems: true,
        ..ON
    };
    install(&mut app, across);
    // RomM's evidence, as its import would give it: one IGDB id for both.
    let romm: HashMap<i64, RommFile> = [1, 7]
        .into_iter()
        .map(|id| {
            let file = RommFile {
                igdb: Some("9".into()),
                matched: RommMatch::HashConfirmed,
                conflict: false,
                title: None,
            };
            (id, file)
        })
        .collect();
    let built = app.one_per_game.built.as_mut().unwrap();
    let mut current = built.systems.clone().expect("worked out when on");
    current.romm = Arc::new(romm);
    let view = core_systems::build(
        &built.index,
        &current.files,
        &current.romm,
        &Default::default(),
    );
    assert_eq!(view.suggestions.len(), 1);
    assert!(view.groups.is_empty());
    current.view = Arc::new(view);
    built.systems = Some(current.clone());
    app.one_per_game.version += 1;
    let mut ids = rows(&mut app, &context);
    ids.sort();
    assert_eq!(ids, [1, 4, 5, 6, 7], "a suggestion changes no rows");

    let group = NewGroup::from_suggestion(
        &current.view.suggestions[0],
        &built_index(&app),
        &current.files,
        &current.romm,
    );
    app.one_per_game.change_systems(
        super::systems::Change::Confirm(vec![group], false),
        &context,
    );
    settle(&mut app);
    // Without an order the system's name decides (no release year does),
    // and the panel says the original is not known; the person's order of
    // systems puts SNES first.
    let ids = rows(&mut app, &context);
    assert!(
        ids.contains(&7) && !ids.contains(&1),
        "MegaDrive leads: {ids:?}"
    );
    let game = app.library.game(7).unwrap().clone();
    let output = context.run(egui::RawInput::default(), |context| {
        #[allow(deprecated)]
        egui::CentralPanel::default().show(context, |ui| app.editions_panel(ui, &game));
    });
    let shown = text(&output).join("\n");
    assert!(shown.contains(super::systems::ORIGINAL_UNKNOWN), "{shown}");
    assert!(!shown.contains("earliest release"), "{shown}");
    app.one_per_game
        .change_systems(super::systems::Change::Order(vec!["SNES".into()]), &context);
    settle(&mut app);
    let ids = rows(&mut app, &context);
    assert!(!ids.contains(&7), "one row for the game: {ids:?}");
    assert!(ids.contains(&1));
    press(&context, &mut app, "2 systems · 3 versions +");
    let ids = rows(&mut app, &context);
    assert!(ids.contains(&7) && ids.contains(&2), "{ids:?}");
    let layout = frame(&context, &mut app, SIZE);
    assert!(
        text_pos(&layout, "Also on Sega Mega Drive / Genesis").is_some(),
        "{:?}",
        text(&layout)
    );
    // Saved beside the version choices, and only there.
    let saved = preferences::load_at(&settings).unwrap();
    assert_eq!(saved.systems.groups.len(), 1);

    // Ungroup, then Undo, from the game's panel.
    let id = saved.systems.groups[0].id.clone();
    app.one_per_game
        .change_systems(super::systems::Change::Ungroup(id.clone()), &context);
    settle(&mut app);
    assert!(rows(&mut app, &context).contains(&7), "apart again");
    let game = app.library.game(7).unwrap().clone();
    let output = context.run(egui::RawInput::default(), |context| {
        #[allow(deprecated)]
        egui::CentralPanel::default().show(context, |ui| app.editions_panel(ui, &game));
    });
    let shapes = text(&output).join("\n");
    assert!(
        shapes.contains("Kept apart by you"),
        "the panel says so: {shapes}"
    );
    let separation = app.one_per_game.systems().unwrap().view.separated[0]
        .id
        .clone();
    app.one_per_game
        .change_systems(super::systems::Change::UndoSeparation(separation), &context);
    settle(&mut app);
    // Grouped again by Undo; still opened, so MegaDrive shows under SNES.
    rows(&mut app, &context);
    assert!(
        app.one_per_game.group_member_row(7).is_some(),
        "grouped again by Undo"
    );
    assert_eq!(
        preferences::load_at(&settings).unwrap().systems.groups[0].id,
        id
    );

    // Choosing another SNES version moves the group's SNES member to it, so
    // Open goes to the version now shown (Codex P2 on #685).
    let snes_lead = |app: &App| {
        let systems = app.one_per_game.systems().unwrap();
        systems.view.groups[0]
            .members
            .iter()
            .find(|member| member.platform == "SNES")
            .map(|member| member.lead)
    };
    assert_ne!(snes_lead(&app), Some(3));
    let index = app.one_per_game.index().unwrap().clone();
    let work = index.work(1).unwrap();
    let japan = work.edition_of(3).unwrap();
    let (work, edition) = preferences::pin_for(work, japan).unwrap();
    app.one_per_game.change_pin(work, Some(edition), &context);
    settle(&mut app);
    assert_eq!(snes_lead(&app), Some(3), "the chosen version leads");
}

/// A game's details name the same verified title on another system with every
/// option off and no RomM, each version in its full catalogue name. Grouping
/// takes a click, and one more shows it as one row.
#[test]
fn game_details_name_the_same_verified_title_on_another_system() {
    let context = egui::Context::default();
    let folder = tempfile::tempdir().unwrap();
    let settings = folder.path().join("p.json");
    let mut app = fixture(&context);
    app.simple.enabled = true;
    let mut lib = library();
    let mut games: Vec<_> = lib.games.iter().map(|game| game.archive.clone()).collect();
    games.push(archive(7, "zed-md", Some("Mega Drive")));
    let mut sources = Sources::clone(&lib.edition_sources.take().unwrap());
    sources.verified.insert(
        7,
        vec![VerifiedEntry {
            source_id: "c".into(),
            game_name: "Zed (Brazil) (Rev 1)".into(),
            rom_name: None,
            sha1: Some(format!("{:040}", 7)),
        }],
    );
    let mut lib = Library::new(games);
    lib.edition_sources = Some(Arc::new(sources));
    app.library = Arc::new(lib);
    app.loaded = true;
    app.router.current = Route::Game(1);
    app.one_per_game.settings = Some(Ok(settings.clone()));
    install(&mut app, ALL_GAMES);
    let panel = |app: &mut App, press: Option<&str>| -> String {
        let game = app.library.game(1).unwrap().clone();
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SIZE.into())),
                    events,
                    ..Default::default()
                },
                |context| {
                    #[allow(deprecated)]
                    egui::CentralPanel::default().show(context, |ui| app.editions_panel(ui, &game));
                },
            )
        };
        let output = draw(app, Vec::new());
        if let Some(label) = press {
            let pos = text_bounds(&output, label)
                .first()
                .unwrap_or_else(|| panic!("{label} not shown: {:?}", text(&output)))
                .center();
            for pressed in [true, false] {
                draw(
                    app,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
        }
        text(&output).join("\n")
    };
    let shown = panel(&mut app, Some("Group as one game"));
    assert!(shown.contains("Also in your library on"), "{shown}");
    assert!(
        shown.contains("Sega Mega Drive / Genesis · Zed (Brazil) (Rev 1)"),
        "the system's full name: {shown}"
    );
    assert!(shown.contains(EUROPE), "this one's name too: {shown}");
    assert!(shown.contains("Not the same game"), "{shown}");
    settle(&mut app);
    let saved = preferences::load_at(&settings).unwrap();
    assert_eq!(saved.systems.groups.len(), 1, "only after the click");
    assert!(
        rows(&mut app, &context).contains(&7),
        "All Games is unchanged"
    );

    let shown = panel(&mut app, Some("Show as one row in Game Library"));
    assert!(shown.contains("On 2 systems"), "{shown}");
    assert!(!shown.contains("matched by RomM"), "{shown}");
    assert!(
        !shown.contains("Also in your library on"),
        "listed once: {shown}"
    );
    assert!(app.one_per_game.view.enabled && app.one_per_game.view.across_systems);
    let ids = rows(&mut app, &context);
    assert!(
        ids.contains(&7) != ids.contains(&1),
        "one row for the game: {ids:?}"
    );
}

fn built_index(app: &App) -> EditionIndex {
    EditionIndex::clone(&app.one_per_game.built.as_ref().unwrap().index)
}

#[test]
fn a_playlist_beside_its_discs_is_not_a_card_of_its_own() {
    let mut files = vec![
        archive(1, "In Cold Blood (USA) (Disc 1)", Some("PSX")),
        archive(2, "In Cold Blood (USA) (Disc 2)", Some("PSX")),
        archive(3, "In Cold Blood (USA)", Some("PSX")),
        // A playlist of another region, or in another folder, is its own game.
        archive(4, "In Cold Blood (Europe)", Some("PSX")),
        archive(5, "In Cold Blood (USA)", Some("PSX")),
    ];
    files[2].absolute_path = "/fixture/In Cold Blood (USA).m3u".into();
    files[3].absolute_path = "/fixture/In Cold Blood (Europe).m3u".into();
    files[4].absolute_path = "/elsewhere/In Cold Blood (USA).m3u".into();
    let library = Library::new(files);
    let index = build_index(
        &inputs(&library, &Sources::default()),
        &Evidence::default(),
        Options::default(),
        &[],
    );
    let base = library.filter(&Filter::default());
    let (rows, _) = project(&base, &library, &index, &HashSet::new());
    let mut ids: Vec<i64> = rows
        .iter()
        .map(|at| library.games[*at].archive.id)
        .collect();
    ids.sort();
    assert!(
        !ids.contains(&3),
        "the playlist beside its discs is hidden: {ids:?}"
    );
    assert!(ids.contains(&4) && ids.contains(&5), "{ids:?}");
    assert_eq!(base.len(), 5, "every file is still in the library");
}
