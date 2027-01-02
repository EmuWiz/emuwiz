use super::*;
use crate::gui_v2::tests::archive;
use archivefs_core::dat::library_identity_summary::LibraryItemHashes;
use archivefs_core::research_results::FindingSummary;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn run(sha1: &str, when: &str, findings: &[(&str, bool)]) -> RunSummary {
    RunSummary {
        game: "Moss Kingdom".into(),
        system_id: "snes".into(),
        sha1: sha1.into(),
        when: when.into(),
        model: "a model".into(),
        folder: PathBuf::new(),
        findings: findings
            .iter()
            .enumerate()
            .map(|(at, (title, confirmed))| FindingSummary {
                number: at + 1,
                title: (*title).into(),
                description: String::new(),
                tool_status: "screen change reproduced".into(),
                has_experiment: true,
                trust: if *confirmed {
                    Trust::ConfirmedByYou("2026-12-30".into())
                } else {
                    Trust::Experimental
                },
            })
            .collect(),
        pictures: 0,
        has_report: true,
    }
}

/// Two runs of one game are one row, and the same finding is counted once.
#[test]
fn runs_of_one_game_become_one_row_with_each_finding_once() {
    let games = per_game(vec![
        run(SHA, "20261231T100000Z", &[("Level select", false)]),
        run(
            SHA,
            "20261230T100000Z",
            &[("Sound test", false), ("Level select", true)],
        ),
    ]);
    assert_eq!(games.len(), 1);
    assert_eq!((games[0].runs, games[0].confirmed()), (2, 1));
    assert_eq!(games[0].when, "20261231T100000Z");
    assert_eq!(
        games[0].findings,
        vec![("Level select".into(), true), ("Sound test".into(), false)]
    );
}

/// A reproduced screen change nobody confirmed stays experimental.
#[test]
fn the_row_counts_the_two_kinds_apart_and_never_says_verified() {
    let words = |findings: &[(&str, bool)]| {
        row_words(&per_game(vec![run(SHA, "20261230T232710Z", findings)])[0])
    };
    assert_eq!(
        words(&[("a", false), ("b", true), ("c", false)]),
        "1 research run, last 2026-12-30 23:27 UTC: 3 findings: 1 confirmed by you, 2 experimental"
    );
    assert!(words(&[("a", false)]).ends_with("1 finding, experimental"));
    assert!(words(&[]).ends_with("nothing found"));
    for findings in [&[("a", false)][..], &[("a", true)], &[]] {
        assert!(!words(findings).to_lowercase().contains("verified"));
    }
}

/// A game is found in the library by checksum only, never by its name.
#[test]
fn researched_games_are_joined_to_the_library_by_checksum() {
    let mut library = Library::new(vec![
        archive(8, "Moss Kingdom", Some("SNES")),
        archive(7, "A renamed copy", Some("SNES")),
    ]);
    for game in &mut library.games {
        if game.archive.id == 7 {
            game.dat_exact_hashes = Some(LibraryItemHashes {
                sha1: Some(SHA.to_uppercase()),
                ..Default::default()
            });
        }
    }
    let other = "f".repeat(40);
    let games = join(
        per_game(vec![
            run(&other, "20261231T100000Z", &[("x", false)]),
            run(SHA, "20261230T100000Z", &[("y", true)]),
        ]),
        &library,
    );
    // The confirmed one is first although the other run is newer.
    assert_eq!(games[0].library, Some(7));
    assert_eq!(games[1].library, None);
}

/// A research folder that cannot be opened is unavailable, never "none".
#[test]
fn a_missing_research_folder_is_unavailable_and_an_empty_one_has_no_games() {
    let folder = tempfile::tempdir().unwrap();
    let library = Library::default();
    let missing = look(&folder.path().join("gone"), &library);
    assert!(missing.games.is_empty());
    assert_eq!(missing.unavailable.len(), SYSTEMS.len());
    assert_eq!(look(folder.path(), &library), Look::default());
}

/// A run that stopped early is counted apart: it never makes a row that says
/// nothing was found. A finished run without findings does.
#[test]
fn a_run_that_stopped_early_is_not_called_nothing_found() {
    let folder = tempfile::tempdir().unwrap();
    let write = |game: &str, sha1: &str, report: bool| {
        let run = folder
            .path()
            .join("systems/snes")
            .join(game)
            .join(&sha1[..8])
            .join("local-20261230T100000Z");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("SHA1"), sha1).unwrap();
        if report {
            std::fs::write(run.join("REPORT.md"), "# Moss Kingdom\n").unwrap();
            std::fs::write(run.join("recipes.json"), "[]").unwrap();
        }
    };
    write("moss-kingdom", SHA, true);
    write("paper-boat", &"f".repeat(40), false);
    let look = look(folder.path(), &Library::default());
    assert_eq!((look.games.len(), look.unfinished), (1, 1));
    assert!(row_words(&look.games[0]).ends_with("nothing found"));
    assert!(stopped_runs_text(look.unfinished).starts_with("1 research run stopped"));
}

/// Tools that do not work must not make results that are there disappear:
/// reading them needs the folder only.
#[test]
fn results_stay_listed_when_the_research_tools_do_not_work() {
    use crate::gui_v2::tests::{fixture, frame, text_pos};
    let folder = tempfile::tempdir().unwrap();
    let run = (folder.path())
        .join("systems/snes/moss-kingdom/01234567")
        .join("local-20261230T100000Z");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join("SHA1"), SHA).unwrap();
    std::fs::write(run.join("REPORT.md"), "# Moss Kingdom\n").unwrap();
    std::fs::write(run.join("recipes.json"), r#"[{"title":"Level select"}]"#).unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    assert!(app.rosetta.bridge.is_err());
    app.rosetta.folder = folder.path().display().to_string();
    app.router.current = Route::Tool(ToolPage::RosettaMuseum);
    let size = [1280.0, 4000.0];
    let shown = (0..100).any(|_| {
        let output = frame(&context, &mut app, size);
        std::thread::sleep(std::time::Duration::from_millis(50));
        text_pos(&output, "Level select").is_some()
    });
    assert!(shown, "the finding is listed without working tools");
}
