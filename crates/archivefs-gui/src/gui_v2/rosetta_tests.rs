//! ROSETTA pages: they render at every size and scale, and opening them (or pressing Start with
//! nothing chosen) never starts research. A fake bridge script records every command it receives.
use std::path::Path;

use archivefs_core::rosetta_bridge::RosettaBridge;
use eframe::egui;

use super::routes::{Route, Section, ToolPage};
use super::tests::{fixture, frame};

/// A fake bridge: logs each command to `calls.txt` and answers with canned JSON.
fn fake_bridge(dir: &Path) -> RosettaBridge {
    fake_bridge_with_status(dir, r#"{"state":"idle"}"#)
}

/// The same fake, but `job-status` answers with `status` (a JSON object).
fn fake_bridge_with_status(dir: &Path, status: &str) -> RosettaBridge {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir.join("tools")).unwrap();
    let script = dir.join("tools/rosetta_bridge.py");
    std::fs::write(
        &script,
        format!(
            r#"#!/bin/sh
echo "$1" >> "{log}"
in=$(cat)
case "$1" in
providers) echo '{{"profiles":[{{"name":"home","base_url":"http://127.0.0.1:8080/v1","model":"m","minutes_per_game":12,"max_turns":50,"tools_ok":true,"vision":false,"has_key":true}}]}}';;
systems) echo '{{"systems":{{"megadrive":{{"supported":true,"reason":""}},"snes":{{"supported":true,"reason":""}},"nes":{{"supported":false,"reason":"not yet"}}}}}}';;
finding-confirm) echo "$in" > "{job}"; echo '{{"confirmed_by_owner":"2027-01-02"}}';;
job-start) echo "$in" > "{job}"; echo '{{"job_id":"J1","pid":1}}';;
compare) echo '{{"runs":[{{"job":"centre:home:independent:x","model":"m","file":"G.md","reproduced":1,"findings":2,"seconds":90,"tokens_in":1000,"tokens_out":200}}]}}';;
version) echo '{{"bridge_version":8}}';;
job-status) echo '{status}';;
*) echo '{{"ok":true}}';;
esac
"#,
            log = dir.join("calls.txt").display(),
            job = dir.join("job.json").display(),
            status = status
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    RosettaBridge::locate(dir)
        .unwrap()
        .with_interpreter("/bin/sh")
}

fn calls(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("calls.txt")).unwrap_or_default()
}

fn settle() {
    std::thread::sleep(std::time::Duration::from_millis(300));
}

#[test]
fn the_rosetta_pages_render_at_every_size_and_scale_and_start_nothing() {
    let dir = tempfile::tempdir().unwrap();
    for route in [
        Route::Tool(ToolPage::ResearchCentre),
        Route::Tool(ToolPage::RosettaMuseum),
        Route::Section(Section::Settings),
    ] {
        for size in [[1920.0, 1080.0], [1024.0, 768.0], [620.0, 480.0]] {
            for scale in [1.0_f32, 1.5, 2.0] {
                let context = egui::Context::default();
                context.set_zoom_factor(scale);
                let mut app = fixture(&context);
                app.rosetta.bridge = Ok(fake_bridge(dir.path()));
                app.settings_expand_all = true;
                app.router.current = route.clone();
                frame(&context, &mut app, size);
                settle();
                frame(&context, &mut app, size);
            }
        }
    }
    let seen = calls(dir.path());
    assert!(
        seen.contains("providers") && seen.contains("systems"),
        "the pages read the profiles: {seen}"
    );
    for forbidden in ["job-start", "provider-save", "provider-delete", "job-stop"] {
        assert!(
            !seen.contains(forbidden),
            "opening a page must not run {forbidden}: {seen}"
        );
    }
}

#[test]
fn start_with_no_game_ticked_starts_nothing_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(fake_bridge(dir.path()));
    app.start_research(&context);
    settle();
    assert!(!calls(dir.path()).contains("job-start"));
    assert!(!app.rosetta.watching);
    assert!(
        app.rosetta
            .notes
            .back()
            .is_some_and(|n| n.contains("Tick at least one game"))
    );
}

#[test]
fn the_nav_labels_match_the_page_titles() {
    let entries = super::nav_groups::ENTRIES;
    for (id, page) in [
        ("rosetta-museum", ToolPage::RosettaMuseum),
        ("research-centre", ToolPage::ResearchCentre),
    ] {
        let entry = entries
            .iter()
            .find(|e| e.id == id)
            .expect("nav entry exists");
        assert_eq!(
            entry.label,
            page.title(),
            "label, page title and breadcrumb must be identical"
        );
    }
}

#[test]
fn a_missing_research_folder_is_explained_not_a_crash() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    assert!(app.rosetta.bridge.is_err());
    frame(&context, &mut app, [1024.0, 768.0]);
    assert!(app.rosetta.bridge.is_err());
}

#[test]
fn a_job_that_is_already_running_is_followed_and_shows_its_activity() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(fake_bridge_with_status(
        dir.path(),
        r#"{"job_id":"j1","state":"running","next_line":1,"lines":["disassembling 000200"],"results":[],"errors":[]}"#,
    ));
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    for _ in 0..8 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    assert!(
        app.rosetta.running(),
        "a job started before this window opened must be followed"
    );
    assert!(
        app.rosetta
            .activity
            .iter()
            .any(|l| l.contains("disassembling 000200")),
        "its live lines must reach the page: {:?}",
        app.rosetta.activity
    );
    assert!(
        !calls(dir.path()).contains("job-start"),
        "following a job never starts one"
    );
}

#[test]
fn a_stale_research_helper_is_refused_with_an_explanation_and_nothing_starts() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = fake_bridge(dir.path());
    // Replace the fake's version answer with an old one.
    let script = dir.path().join("tools/rosetta_bridge.py");
    let text = std::fs::read_to_string(&script)
        .unwrap()
        .replace(r#""bridge_version":8"#, r#""bridge_version":1"#);
    std::fs::write(&script, text).unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(bridge);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    for _ in 0..8 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    let message = app
        .rosetta
        .bridge
        .as_ref()
        .err()
        .cloned()
        .unwrap_or_default();
    assert!(message.contains("out of date"), "{message}");
    assert!(!calls(dir.path()).contains("job-start"));
}

#[test]
fn updating_the_research_tools_installs_the_shipped_helper_only_when_asked() {
    use archivefs_core::rosetta_bridge::HELPER_FILES;
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(tools.join("rosetta_bridge.py"), "old helper").unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.folder = dir.path().display().to_string();
    app.rosetta.relocate();
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    // Showing the page (even with a stale helper) writes nothing: only the button does.
    for _ in 0..3 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    assert_eq!(
        std::fs::read_to_string(tools.join("rosetta_bridge.py")).unwrap(),
        "old helper"
    );
    app.rosetta.update_helper(&context);
    for _ in 0..8 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    assert_eq!(
        std::fs::read_to_string(tools.join("rosetta_bridge.py")).unwrap(),
        HELPER_FILES[0].1
    );
    assert!(
        app.rosetta
            .notes
            .iter()
            .any(|n| n.contains("Research tools updated"))
    );
}

fn shown_text(output: &egui::FullOutput) -> String {
    fn collect(shape: &egui::epaint::Shape, text: &mut String) {
        match shape {
            egui::epaint::Shape::Text(t) => {
                text.push_str(t.galley.text());
                text.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, text)),
            _ => {}
        }
    }
    let mut text = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

fn research_page(
    app: &mut super::App,
    context: &egui::Context,
    profiles: Vec<archivefs_core::rosetta_bridge::Profile>,
) -> String {
    app.rosetta.profiles = profiles;
    app.rosetta.profiles_loaded = true;
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    frame(context, app, [1280.0, 900.0]);
    shown_text(&frame(context, app, [1280.0, 900.0]))
}

#[test]
fn with_no_ai_model_the_research_centre_offers_setup_and_says_where_it_leads() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(fake_bridge(dir.path()));
    let text = research_page(&mut app, &context, Vec::new());
    assert!(text.contains("No AI model set up"), "{text}");
    assert!(text.contains("Set up an AI model"), "{text}");
    assert!(!text.contains("AI model ready"), "{text}");
    // the page header is drawn once by the shell; the page no longer repeats it with a second subtitle
    assert!(
        !text.contains("Investigate games for hidden menus, debug features and unused content"),
        "{text}"
    );
}

#[test]
fn a_ready_model_is_shown_as_ready_with_no_setup_card() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(fake_bridge(dir.path()));
    let ready = archivefs_core::rosetta_bridge::Profile {
        name: "home".into(),
        base_url: "http://127.0.0.1:8080/v1".into(),
        model: "m".into(),
        tools_ok: Some(true),
        ..Default::default()
    };
    let text = research_page(&mut app, &context, vec![ready]);
    assert!(text.contains("AI model ready"), "{text}");
    assert!(!text.contains("No AI model set up"), "{text}");
}

#[test]
fn setup_from_the_research_centre_opens_providers_keeps_the_choices_and_offers_the_way_back() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(fake_bridge(dir.path()));
    app.rosetta.research.chosen_games.insert(7);
    app.rosetta.research.mode = "combined".into();
    // egui animates a section opening; with no animation time the test sees the end state at once
    context.style_mut(|style| style.animation_time = 0.0);
    app.open_ai_providers();
    assert_eq!(app.router.current, Route::Section(Section::Settings));
    let text = {
        frame(&context, &mut app, [1280.0, 900.0]);
        settle();
        shown_text(&frame(&context, &mut app, [1280.0, 900.0]))
    };
    assert!(text.contains("Back to the Research Centre"), "{text}");
    assert!(
        text.contains("ROSETTA folder"),
        "the AI Providers section is open on arrival: {text}"
    );
    assert!(!app.rosetta.setup_from_research, "the request is used once");
    // the way back is the same page with everything still chosen
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    assert!(app.rosetta.research.chosen_games.contains(&7));
    assert_eq!(app.rosetta.research.mode, "combined");
}

#[test]
fn whats_new_lists_the_research_centre_and_museum_with_their_limits_and_every_card_opens_a_page() {
    let cards = super::whats_new::earlier_cards();
    for title in ["Research a game's hidden features", "ROSETTA Museum"] {
        let card = cards.iter().find(|c| c.title == title).expect(title);
        assert!(!card.limit.is_empty(), "{title}: its limit stays visible");
    }
    let research = cards
        .iter()
        .find(|c| c.title.starts_with("Research a game"))
        .unwrap();
    assert_eq!(research.route, Route::Tool(ToolPage::ResearchCentre));
}

#[test]
fn every_whats_new_button_opens_its_own_page() {
    let context = egui::Context::default();
    context.style_mut(|s| s.animation_time = 0.0);
    let mut every: Vec<_> = super::whats_new::entries()
        .into_iter()
        .map(|e| e.card)
        .collect();
    every.extend(super::whats_new::earlier_dev106_cards());
    every.extend(super::whats_new::earlier_cards());
    for card in every {
        let mut app = fixture(&context);
        app.go(card.route.clone());
        frame(&context, &mut app, [1280.0, 900.0]);
        let text = shown_text(&frame(&context, &mut app, [1280.0, 900.0]));
        assert_eq!(
            app.router.current, card.route,
            "{}: stayed on its page",
            card.title
        );
        let title = match &card.route {
            route if super::routes::sidebar_name(route).is_some() => {
                super::routes::sidebar_name(route).unwrap()
            }
            Route::Section(section) => section.title(),
            Route::Tool(page) => page.title(),
            Route::FolderSystems => "Detect Systems",
            Route::RenameGames => "Rename Games",
            other => panic!("{}: unexpected route {other:?}", card.title),
        };
        assert!(
            text.contains(title),
            "{}: the page it opens ({title}) is not what is drawn:\n{text}",
            card.title
        );
        assert!(
            !text.contains(super::whats_new::HEADING),
            "{}: still on Home",
            card.title
        );
    }
}

#[test]
fn updating_never_replaces_a_newer_research_helper() {
    let dir = tempfile::tempdir().unwrap();
    let tools = dir.path().join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(tools.join("rosetta_bridge.py"), "BRIDGE_VERSION = 99\n").unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.folder = dir.path().display().to_string();
    app.rosetta.relocate();
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    app.rosetta.update_helper(&context);
    for _ in 0..8 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    assert_eq!(
        std::fs::read_to_string(tools.join("rosetta_bridge.py")).unwrap(),
        "BRIDGE_VERSION = 99\n"
    );
    assert!(
        app.rosetta
            .notes
            .iter()
            .any(|n| n.contains("newer than the ones in this EmuWiz"))
    );
}

fn library_archive(
    id: i64,
    platform: &str,
    kind: &str,
    path: &str,
) -> archivefs_core::PersistedArchive {
    let mut a = super::tests::archive(id, &format!("Disposable {id}"), Some(platform));
    a.absolute_path = path.into();
    a.archive_kind = kind.into();
    a
}

const SNES: &str = "SNES";
const MD: &str = "MegaDrive";

#[test]
fn a_game_is_matched_to_a_research_system_by_what_it_is() {
    use super::research_centre::research_system_of as of;
    let game = |a| super::library::Game::from_archive(a);
    assert_eq!(
        of(&game(library_archive(1, MD, "megadrive_rom", "/g/a.md"))),
        Some("megadrive")
    );
    assert_eq!(
        of(&game(library_archive(
            2,
            SNES,
            "direct_game_image",
            "/g/a.sfc"
        ))),
        Some("snes")
    );
    assert_eq!(
        of(&game(library_archive(
            3,
            SNES,
            "direct_game_image",
            "/g/a.SMC"
        ))),
        Some("snes")
    );
    // not a plain game file, another platform, or another extension: never offered
    assert_eq!(of(&game(library_archive(4, SNES, "zip", "/g/a.zip"))), None);
    assert_eq!(
        of(&game(library_archive(
            5,
            MD,
            "direct_game_image",
            "/g/a.sfc"
        ))),
        None
    );
    assert_eq!(
        of(&game(library_archive(
            6,
            SNES,
            "direct_game_image",
            "/g/a.nes"
        ))),
        None
    );
}

#[test]
fn start_sends_the_chosen_system_and_only_its_plain_game_files() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = fake_bridge(dir.path());
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = std::sync::Arc::new(super::library::Library::new(vec![
        library_archive(1, SNES, "direct_game_image", "/library/Snes Game (USA).sfc"),
        library_archive(2, MD, "megadrive_rom", "/library/Mega Game (USA).md"),
        library_archive(3, SNES, "zip", "/library/Packed.zip"),
    ]));
    app.rosetta.bridge = Ok(bridge);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    for _ in 0..6 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    assert!(app.rosetta.system_ready("snes") && !app.rosetta.system_ready("nes"));
    app.rosetta.research.system = "snes".into();
    app.rosetta.research.mode = "documented".into();
    // a Mega Drive game ticked earlier must not travel with an SNES run
    app.rosetta.research.chosen_games = [1, 2, 3].into_iter().collect();
    app.start_research(&context);
    for _ in 0..6 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    let job = std::fs::read_to_string(dir.path().join("job.json")).unwrap();
    assert!(job.contains("\"system\":\"snes\""), "{job}");
    assert!(job.contains("Snes Game (USA).sfc"), "{job}");
    assert!(
        !job.contains("Mega Game") && !job.contains("Packed.zip"),
        "{job}"
    );
}

#[test]
fn try_again_sends_the_library_file_the_goal_more_time_and_the_wish_to_repeat() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = fake_bridge(dir.path());
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = std::sync::Arc::new(super::library::Library::new(vec![
        library_archive(1, MD, "megadrive_rom", "/library/Mega Game (USA).md"),
        library_archive(2, MD, "megadrive_rom", "/library/Other (USA).md"),
    ]));
    app.rosetta.bridge = Ok(bridge);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    for _ in 0..6 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    // As the runner writes it: the game is a file name, not a path.
    let rec = serde_json::from_str(
        r#"{"job_key":"k","state":"stopped","reason":"stopped: budget used, nothing verified",
            "request":{"system":"megadrive","mode":"independent","profiles":["my ai"],"minutes":15,
            "objective":{"kind":"goal","goal_id":"health"},"game":"Mega Game (USA).md"}}"#,
    )
    .unwrap();
    app.repeat_investigation(&context, 1, &rec);
    for _ in 0..6 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    let job = std::fs::read_to_string(dir.path().join("job.json")).unwrap();
    for want in [
        "/library/Mega Game (USA).md",
        "\"goal_id\":\"health\"",
        "\"minutes\":30",
        "\"again\":true",
    ] {
        assert!(job.contains(want), "{want} missing in {job}");
    }
    assert!(!job.contains("Other (USA)"), "{job}");
    // The press is always answered on the page.
    assert!(
        app.rosetta
            .notes
            .iter()
            .any(|n| n.contains("Starting this investigation"))
    );
}

#[test]
fn the_persons_own_confirmation_is_sent_for_that_finding_and_answered_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = fake_bridge(dir.path());
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(bridge);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    app.rosetta
        .confirm_finding(&context, "k1".into(), "run#2".into(), true);
    assert_eq!(app.rosetta.confirm_answer.as_ref().unwrap().2, "Saving…");
    for _ in 0..6 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    let sent = std::fs::read_to_string(dir.path().join("job.json")).unwrap();
    for want in [
        "\"job_key\":\"k1\"",
        "\"finding_id\":\"run#2\"",
        "\"confirmed\":true",
    ] {
        assert!(sent.contains(want), "{want} missing in {sent}");
    }
    let (key, id, text) = app.rosetta.confirm_answer.clone().unwrap();
    assert_eq!((key.as_str(), id.as_str()), ("k1", "run#2"));
    assert_eq!(text, "Saved as your own confirmation.");
}

#[test]
fn archived_games_are_offered_by_kind_and_platform_without_opening_anything() {
    use super::research_centre::archived_research_system_of as of;
    let game = |a| super::library::Game::from_archive(a);
    assert_eq!(
        of(&game(library_archive(1, MD, "zip", "/nowhere/a.zip"))),
        Some("megadrive")
    );
    assert_eq!(
        of(&game(library_archive(2, MD, "sevenzip", "/nowhere/a.7z"))),
        Some("megadrive")
    );
    assert_eq!(
        of(&game(library_archive(3, SNES, "zip", "/nowhere/a.zip"))),
        Some("snes")
    );
    // no staging exists for RAR, and other systems are not research systems
    assert_eq!(
        of(&game(library_archive(4, MD, "rar", "/nowhere/a.rar"))),
        None
    );
    assert_eq!(
        of(&game(library_archive(5, "NES", "zip", "/nowhere/a.zip"))),
        None
    );
}

#[test]
fn a_picture_beside_a_record_is_read_once_and_a_missing_one_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = fake_bridge(dir.path());
    let root = bridge.collection_root().unwrap();
    let key = "c".repeat(64);
    let folder = root.join("research/jobs").join(&key);
    std::fs::create_dir_all(&folder).unwrap();
    image::RgbaImage::from_pixel(32, 24, image::Rgba([9, 8, 7, 255]))
        .save(folder.join("with.png"))
        .unwrap();
    std::fs::write(folder.join("broken.png"), b"not a picture").unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(bridge);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    for name in ["with.png", "with.png", "broken.png", "gone.png"] {
        app.rosetta.want_picture(&context, &key, name);
    }
    assert_eq!(app.rosetta.pictures.len(), 3);
    for _ in 0..6 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    let held = |name: &str| {
        app.rosetta.pictures[&(key.clone(), name.to_string())]
            .as_ref()
            .expect("answered")
    };
    assert_eq!(held("with.png").as_ref().unwrap().size(), [32, 24]);
    assert_eq!(
        held("broken.png").as_ref().err().unwrap(),
        "the picture cannot be read"
    );
    assert_eq!(
        held("gone.png").as_ref().err().unwrap(),
        "the picture is no longer there"
    );
}

#[test]
fn a_game_inside_an_archive_is_not_called_unsupported_beside_investigate() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let game = |a| super::library::Game::from_archive(a);
    let zip = game(library_archive(1, MD, "zip", "/nowhere/a.zip"));
    let seven = game(library_archive(2, SNES, "sevenzip", "/nowhere/a.7z"));
    let rar = game(library_archive(3, MD, "rar", "/nowhere/a.rar"));
    let nes = game(library_archive(4, "NES", "zip", "/nowhere/a.zip"));
    // Not asked yet, then asked: both systems are taken, then Super Nintendo is not.
    app.rosetta.systems = Vec::new();
    assert_eq!(app.rosetta.takes(&zip), (Some("megadrive"), true));
    assert_eq!(app.rosetta.takes(&seven), (Some("snes"), true));
    app.rosetta.systems = vec![
        ("megadrive".into(), true, String::new()),
        ("snes".into(), false, String::new()),
    ];
    assert_eq!(app.rosetta.takes(&zip), (Some("megadrive"), true));
    assert_eq!(app.rosetta.takes(&seven), (Some("snes"), false));
    assert_eq!(app.rosetta.takes(&rar), (None, false));
    assert_eq!(app.rosetta.takes(&nes), (None, false));
}

#[test]
fn start_prepares_a_zipped_game_as_a_plain_file_and_sends_that_file() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let bridge = fake_bridge(dir.path());
    let zip_path = dir.path().join("Zipped Mega (USA).zip");
    {
        let mut rom = vec![0u8; 0x400];
        rom[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        zip.start_file(
            "Zipped Mega (USA).md",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(&rom).unwrap();
        zip.finish().unwrap();
    }
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = std::sync::Arc::new(super::library::Library::new(vec![library_archive(
        1,
        MD,
        "zip",
        zip_path.to_str().unwrap(),
    )]));
    app.rosetta.bridge = Ok(bridge);
    app.router.current = Route::Tool(ToolPage::ResearchCentre);
    for _ in 0..6 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
    }
    app.rosetta.research.mode = "documented".into();
    app.rosetta.research.chosen_games = [1].into_iter().collect();
    app.start_research(&context);
    for _ in 0..40 {
        frame(&context, &mut app, [1024.0, 768.0]);
        settle();
        if dir.path().join("job.json").exists() {
            break;
        }
    }
    let job = std::fs::read_to_string(dir.path().join("job.json")).unwrap();
    assert!(job.contains("Zipped Mega (USA).md"), "{job}");
    assert!(!job.contains(".zip"), "{job}");
    // the archive itself is untouched
    assert!(zip_path.is_file());
}

/// The "Run" part of the Research Centre drawn on its own, so its text is not cut off by the page's scroll area.
fn controls_text(app: &mut super::App, context: &egui::Context) -> String {
    let output = context.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| app.research_controls(ui, ctx));
    });
    shown_text(&output)
}

#[test]
fn pressing_start_with_nothing_ticked_shows_the_reason_on_the_research_centre() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(fake_bridge(dir.path()));
    // Before the click the page already says what is missing.
    let before = controls_text(&mut app, &context);
    assert!(
        before.contains("Before you start: tick at least one game"),
        "{before}"
    );
    app.start_research(&context);
    let after = controls_text(&mut app, &context);
    assert!(
        after.contains("Tick at least one game first."),
        "the note is drawn: {after}"
    );
}

#[test]
fn with_a_game_but_no_model_the_page_names_the_documented_way_out() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(fake_bridge(dir.path()));
    app.rosetta
        .research
        .manual
        .push(std::path::PathBuf::from("/x/game.md"));
    let text = controls_text(&mut app, &context);
    assert!(text.contains("choose an AI model above"), "{text}");
    assert!(text.contains("Previously documented discoveries"), "{text}");
    app.rosetta.research.mode = "documented".into();
    let text = controls_text(&mut app, &context);
    assert!(!text.contains("Before you start"), "{text}");
}

#[test]
fn the_only_ready_model_is_ticked_once_and_an_untick_is_respected() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Ok(fake_bridge(dir.path()));
    let ready = archivefs_core::rosetta_bridge::Profile {
        name: "home".into(),
        base_url: "http://127.0.0.1:8080/v1".into(),
        model: "m".into(),
        tools_ok: Some(true),
        ..Default::default()
    };
    research_page(&mut app, &context, vec![ready.clone()]);
    assert!(app.rosetta.research.chosen_profiles.contains("home"));
    app.rosetta.research.chosen_profiles.clear();
    research_page(&mut app, &context, vec![ready]);
    assert!(
        app.rosetta.research.chosen_profiles.is_empty(),
        "a model the person unticked is not ticked again"
    );
}

#[test]
fn an_unusable_helper_answers_the_click_instead_of_returning_silently() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.rosetta.bridge = Err("the helper is missing".into());
    app.rosetta.spawn(&context, |_| unreachable!());
    assert!(
        app.rosetta
            .notes
            .back()
            .is_some_and(|n| n.contains("Research is not available") && n.contains("missing"))
    );
}

#[test]
fn the_lock_refusal_is_said_in_plain_words() {
    let said = super::rosetta_hub::plain_refusal("research is already running");
    assert!(said.contains("Wait for it to finish"), "{said}");
    assert_eq!(super::rosetta_hub::plain_refusal("other"), "other");
}
