//! Doctor's links finding, drawn through the real `App::show` with saved
//! results in a scratch folder. No library, link or game file is needed
//! beyond the test's own.

use super::*;
use crate::gui_v2::routes::Section;
use crate::gui_v2::tests::{fixture, frame, text, text_pos};
use std::os::unix::fs::symlink;
use std::path::Path;

const SIZE: [f32; 2] = [1440.0, 1600.0];

/// Saved results: `moved` links whose files moved, and links into storage
/// that is not there.
fn saved(dir: &Path, moved: usize) -> Places {
    let games = dir.join("games");
    let folder = games.join("atari-st");
    std::fs::create_dir_all(&folder).unwrap();
    let rows: Vec<String> = (0..moved)
        .map(|number| {
            let link = folder.join(format!("Game {number}.st"));
            let says = format!("/emuwiz-test-old-folder/Game {number}.st");
            symlink(&says, &link).unwrap();
            format!(r#"{{"link":"{}","says":"{says}"}}"#, link.display())
        })
        .collect();
    let store = dir.join(link_check::FILE_NAME);
    std::fs::write(
        &store,
        format!(
            r#"{{"folders":[{{"folder":"{}","checked_at_unix":1800000000,"moved":[{}],"unavailable":{{"/emuwiz-test-away":1200}}}}]}}"#,
            games.display(),
            rows.join(",")
        ),
    )
    .unwrap();
    Places {
        store,
        records: None,
        folders: vec![games],
    }
}

fn doctor(context: &egui::Context, places: Places) -> App {
    let mut app = fixture(context);
    app.simple.enabled = true;
    app.loaded = true;
    app.tools.broken_links.source = Source::Fixed(places);
    app.router.go(Route::Section(Section::Setup));
    app
}

/// Draws until the worker's answer is in, then once more.
fn settled(context: &egui::Context, app: &mut App) -> Vec<String> {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        frame(context, app, SIZE);
        if app.tools.broken_links.receiver.is_none() {
            return text(&frame(context, app, SIZE));
        }
        assert!(Instant::now() < until, "the worker did not answer");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn says(strings: &[String], wanted: &str) -> bool {
    strings.iter().any(|shown| shown.contains(wanted))
}

#[test]
fn doctor_says_how_many_games_point_to_moved_files_and_opens_repair_links() {
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = doctor(&context, saved(dir.path(), 3));
    frame(&context, &mut app, SIZE);
    assert!(
        app.tools.broken_links.receiver.is_some(),
        "read on a worker, never while drawing"
    );
    let strings = settled(&context, &mut app);
    assert!(
        says(&strings, "3 games point to files that were moved"),
        "{strings:?}"
    );
    assert!(says(&strings, "atari-st: 3"));
    // Storage that is not connected is named, with its own number.
    assert!(says(
        &strings,
        "1,200 links lead to /emuwiz-test-away, which is not connected (or is empty). They are not counted as broken."
    ));
    assert!(!app.reconcile.evidence.busy(), "reading it starts no check");

    let output = frame(&context, &mut app, SIZE);
    let button = text_pos(&output, "Open Repair links").expect("offered");
    for pressed in [true, false] {
        let _ = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(SIZE[0], SIZE[1]),
                )),
                events: vec![
                    egui::Event::PointerMoved(button),
                    egui::Event::PointerButton {
                        pos: button,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |context| app.show(context),
        );
    }
    assert_eq!(app.router.current, Route::LibraryFiles);
    assert!(app.reconcile.evidence_open);
    assert!(app.reconcile.evidence.on_repair_tab());
}

#[test]
fn one_moved_game_is_said_in_the_singular_and_none_says_nothing() {
    assert_eq!(headline(1), "1 game points to a file that was moved");
    assert_eq!(
        headline(8_046),
        "8,046 games point to files that were moved"
    );
    let dir = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = doctor(&context, saved(dir.path(), 1));
    assert!(says(
        &settled(&context, &mut app),
        "1 game points to a file that was moved"
    ));

    let nothing = Places {
        store: dir.path().join("never-written.json"),
        records: None,
        folders: vec![dir.path().join("games")],
    };
    let mut app = doctor(&context, nothing);
    let strings = settled(&context, &mut app);
    assert!(!says(&strings, "files that were moved"));
    assert!(!says(&strings, "Open Repair links"));
    assert!(!says(&strings, "storage that is not connected"));
}

#[test]
fn many_folders_are_named_up_to_a_few() {
    let folders = |count: usize| LinkFindings {
        moved_by_folder: (0..count)
            .map(|number| (PathBuf::from(format!("/g/system-{number}")), 1_000))
            .collect(),
        ..LinkFindings::default()
    };
    assert_eq!(by_folder(&folders(2)), "system-0: 1,000, system-1: 1,000");
    assert!(by_folder(&folders(5)).ends_with("system-3: 1,000 and 1 more folder"));
    assert!(by_folder(&folders(9)).ends_with("and 5 more folders"));
}
