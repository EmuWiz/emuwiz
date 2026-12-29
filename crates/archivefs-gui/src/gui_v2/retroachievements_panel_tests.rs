//! Synthetic games and answers only: no test contacts RetroAchievements.

use super::super::library::Library;
use super::super::tests::archive;
use super::*;
use archivefs_core::dat::library_identity_summary::LibraryItemHashes;
use archivefs_core::retroachievements::lookup::EarnedAchievement;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MD5: &str = "0123456789abcdef0123456789abcdef";
const USER: &str = "synthetic_player";

fn game(id: i64, platform: &str, exact: bool) -> Game {
    let mut game = Library::new(vec![archive(id, "Example Quest", Some("SNES"))])
        .games
        .remove(0);
    game.platform = platform.to_string();
    if exact {
        game.dat_exact = Some(None);
        game.dat_exact_hashes = Some(LibraryItemHashes {
            size_bytes: Some(4),
            crc32: None,
            md5: Some(MD5.to_ascii_uppercase()),
            sha1: None,
            sha256: None,
        });
    } else {
        // A checksum from a check that found nothing is never used.
        game.saved_hashes = Some(LibraryItemHashes {
            size_bytes: Some(4),
            crc32: None,
            md5: Some(MD5.into()),
            sha1: None,
            sha256: None,
        });
    }
    game
}

fn recognised() -> CheckOutcome {
    CheckOutcome::Recognised {
        game: ListedGame {
            id: 101,
            title: "Example Quest".into(),
            num_achievements: 2,
            points: 15,
            hashes: vec![MD5.into()],
        },
        progress: Some(GameProgress {
            game_id: 101,
            title: "Example Quest".into(),
            num_achievements: 2,
            awarded: 1,
            awarded_hardcore: 0,
            completion: Some("50.00%".into()),
            achievements: vec![EarnedAchievement {
                id: 1,
                title: "First".into(),
                description: None,
                points: 5,
                earned: Some("2026-01-02 03:04:05".into()),
                earned_hardcore: None,
            }],
        }),
    }
}

struct Setup {
    _dir: tempfile::TempDir,
    config: PathBuf,
    asked: Arc<Mutex<Vec<Ask>>>,
    state: State,
}

fn setup(answer: Result<CheckOutcome, String>) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    std::fs::create_dir(&config).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let lookup: Lookup = Arc::new(move |ask: &Ask| {
        seen.lock().unwrap().push(ask.clone());
        answer.clone()
    });
    let state = State::with(Some(config.clone()), Some(dir.path().to_path_buf()), lookup);
    Setup {
        _dir: dir,
        config,
        asked,
        state,
    }
}

fn settle(state: &mut State, game: &Game) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        state.poll();
        let lines = state.summary(game);
        if lines.iter().all(|line| !line.starts_with("Asking")) || Instant::now() > deadline {
            return lines;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn only_a_supported_system_with_an_exact_catalogue_match_can_be_looked_up() {
    assert_eq!(basis(&game(1, "SNES", true)), Basis::Ready(MD5.into()));
    assert_eq!(
        basis(&game(2, "SNES", false)),
        Basis::Unavailable(NEEDS_EXACT_MATCH)
    );
    assert_eq!(
        basis(&game(3, "PSX", true)),
        Basis::Unavailable(NOT_SUPPORTED)
    );
}

#[test]
fn nothing_is_asked_without_a_key_or_a_click() {
    let mut setup = setup(Ok(recognised()));
    let game = game(1, "SNES", true);
    assert_eq!(setup.state.summary(&game), vec![NEEDS_KEY.to_string()]);
    assert!(!setup.state.start(&game, None));
    assert!(setup.asked.lock().unwrap().is_empty());
}

#[test]
fn a_click_with_an_account_shows_the_achievements_earned_and_says_it_is_not_verification() {
    let mut setup = setup(Ok(recognised()));
    setup.state.typed_user = USER.into();
    setup.state.typed_key = "synthetic-ra-test-value".into();
    setup.state.save_account();
    assert!(setup.state.typed_key.is_empty(), "the typed key is cleared");
    assert!(private_key_path_in(&setup.config, Provider::RetroAchievements).is_file());

    let game = game(1, "SNES", true);
    assert!(setup.state.summary(&game).is_empty(), "idle until clicked");
    assert!(setup.state.start(&game, None));
    let lines = settle(&mut setup.state, &game);
    assert!(lines[0].starts_with("Recognised by RetroAchievements: Example Quest"));
    assert_eq!(lines[1], "You have earned 1 of 2 (50.00%).");
    assert!(lines.contains(&NOT_VERIFICATION.to_string()));
    let asked = setup.asked.lock().unwrap();
    assert_eq!(
        *asked,
        vec![Ask {
            platform: "SNES".into(),
            md5: MD5.into(),
            username: Some(USER.into()),
        }]
    );
}

#[test]
fn a_failure_is_shown_in_plain_words_and_removing_the_account_forgets_everything() {
    let mut setup = setup(Err(
        "RetroAchievements did not accept the web API key.".into()
    ));
    setup.state.typed_key = "synthetic-ra-test-value".into();
    setup.state.save_account();
    let game = game(1, "SNES", true);
    assert!(setup.state.start(&game, None));
    let lines = settle(&mut setup.state, &game);
    assert_eq!(
        lines,
        vec!["RetroAchievements did not accept the web API key.".to_string()]
    );
    assert_eq!(setup.asked.lock().unwrap()[0].username, None);

    setup.state.remove_account();
    assert!(!private_key_path_in(&setup.config, Provider::RetroAchievements).exists());
    assert_eq!(setup.state.summary(&game), vec![NEEDS_KEY.to_string()]);
}

#[test]
fn each_answer_reads_as_plain_english() {
    assert_eq!(outcome_lines(&CheckOutcome::NotListed), vec![NOT_LISTED]);
    assert_eq!(
        outcome_lines(&CheckOutcome::Several(vec![1, 2])),
        vec![SEVERAL]
    );
    let CheckOutcome::Recognised { game, .. } = recognised() else {
        unreachable!()
    };
    let lines = outcome_lines(&CheckOutcome::Recognised {
        game,
        progress: None,
    });
    assert_eq!(lines[1], NO_ACCOUNT);
}
