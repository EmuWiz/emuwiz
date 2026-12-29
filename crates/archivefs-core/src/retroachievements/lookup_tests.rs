//! Synthetic answers only: no request ever leaves this computer, and no real
//! account, key or library name appears here.

use std::sync::Arc;

use super::*;
use crate::metadata_aggregation::Provider;
use crate::metadata_engine::http::UreqEngineTransport;
use crate::metadata_engine::http::test_server::{Response, TestServer};
use crate::metadata_engine::limiter::{
    LimitedEngineTransport, Priority, RequestLimiter, SystemClock,
};

const KEY: &str = "synthetic-ra-test-value";
const USER: &str = "synthetic_player";
const HASH_A: &str = "0123456789abcdef0123456789abcdef";
const HASH_B: &str = "fedcba9876543210fedcba9876543210";
const NOW: i64 = 1_800_000_000;

fn list_json() -> String {
    format!(
        r#"[
        {{"ID": 101, "Title": "Example Quest", "ConsoleID": 3, "NumAchievements": 2, "Points": 15,
          "Hashes": ["{upper}", "not-a-checksum"]}},
        {{"ID": 102, "Title": "No Cheevos Yet", "ConsoleID": 3, "NumAchievements": 0, "Points": 0,
          "Hashes": ["{b}"]}},
        {{"ID": 999, "Title": "Elsewhere", "ConsoleID": 4, "NumAchievements": 5, "Hashes": ["{a}"]}},
        {{"Title": "No id"}}
    ]"#,
        upper = HASH_A.to_ascii_uppercase(),
        a = HASH_A,
        b = HASH_B
    )
}

fn progress_json() -> &'static str {
    r#"{"ID": 101, "Title": "Example Quest", "NumAchievements": 2,
        "NumAwardedToUser": 1, "NumAwardedToUserHardcore": 0, "UserCompletion": "50.00%",
        "Achievements": {
          "2": {"ID": 2, "Title": "Second", "Description": "Do the second thing", "Points": 10, "DisplayOrder": 2},
          "1": {"ID": 1, "Title": "First", "Description": "Do the first thing", "Points": 5, "DisplayOrder": 1,
                "DateEarned": "2026-01-02 03:04:05"}
        }}"#
}

fn server() -> TestServer {
    TestServer::start(|request| {
        if request.path.contains("API_GetGameList.php") {
            Response::ok(list_json())
        } else if request.path.contains("API_GetGameInfoAndUserProgress.php") {
            Response::ok(progress_json())
        } else {
            Response::status(404)
        }
    })
}

fn limited() -> LimitedEngineTransport<UreqEngineTransport> {
    LimitedEngineTransport::new(
        UreqEngineTransport::new(),
        RequestLimiter::with_clock(Arc::new(SystemClock), None),
        Provider::RetroAchievements,
        Priority::Foreground,
    )
}

fn key() -> ProviderKey {
    ProviderKey::parse(KEY).unwrap()
}

#[test]
fn a_console_list_keeps_only_that_consoles_games_and_real_checksums() {
    let list = parse_game_list(list_json().as_bytes(), 3, NOW).unwrap();
    let ids: Vec<u32> = list.games.iter().map(|game| game.id).collect();
    assert_eq!(ids, vec![101, 102]);
    assert_eq!(list.games[0].hashes, vec![HASH_A.to_string()]);
    assert!(list.is_fresh(NOW + 60));
    assert!(!list.is_fresh(NOW + GAME_LIST_MAX_AGE_SECONDS));
}

#[test]
fn a_checksum_is_recognised_once_and_never_guessed_between_two_games() {
    let mut list = parse_game_list(list_json().as_bytes(), 3, NOW).unwrap();
    match recognise(&list, &HASH_A.to_ascii_uppercase()) {
        Recognition::Recognised(game) => assert_eq!(game.id, 101),
        other => panic!("expected one game, got {other:?}"),
    }
    assert_eq!(
        recognise(&list, "00000000000000000000000000000000"),
        Recognition::NotListed
    );
    assert_eq!(recognise(&list, "short"), Recognition::NotListed);
    list.games[1].hashes.push(HASH_A.to_string());
    assert_eq!(
        recognise(&list, HASH_A),
        Recognition::Several(vec![101, 102])
    );
}

#[test]
fn progress_lists_achievements_in_display_order_with_what_was_earned() {
    let progress = parse_progress(progress_json().as_bytes()).unwrap();
    assert_eq!(progress.game_id, 101);
    assert_eq!((progress.num_achievements, progress.awarded), (2, 1));
    assert_eq!(progress.completion.as_deref(), Some("50.00%"));
    let titles: Vec<&str> = progress
        .achievements
        .iter()
        .map(|a| a.title.as_str())
        .collect();
    assert_eq!(titles, vec!["First", "Second"]);
    assert!(progress.achievements[0].earned.is_some());
    assert!(progress.achievements[1].earned.is_none());
}

#[test]
fn one_click_fetches_the_console_list_once_then_only_progress_through_the_limiter() {
    let server = server();
    let transport = limited();
    let key = key();
    let client = Client::new(&transport, &key).with_base(&format!("{}/API/", server.origin));
    let data = tempfile::tempdir().unwrap();

    let outcome = check_game(&client, "SNES", Some(HASH_A), Some(USER), data.path(), NOW).unwrap();
    match &outcome {
        CheckOutcome::Recognised {
            game,
            progress: Some(progress),
        } => {
            assert_eq!(game.id, 101);
            assert_eq!(progress.awarded, 1);
        }
        other => panic!("expected progress, got {other:?}"),
    }
    // Second check of the same console: the kept list is used.
    check_game(
        &client,
        "SNES",
        Some(HASH_A),
        Some(USER),
        data.path(),
        NOW + 10,
    )
    .unwrap();

    let requests = server.requests.lock().unwrap();
    let paths: Vec<&str> = requests.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths
            .iter()
            .filter(|p| p.contains("API_GetGameList.php"))
            .count(),
        1
    );
    assert_eq!(
        paths
            .iter()
            .filter(|p| p.contains("API_GetGameInfoAndUserProgress.php"))
            .count(),
        2
    );
    let list_call = paths
        .iter()
        .find(|p| p.contains("API_GetGameList.php"))
        .unwrap();
    // Only the console number (and the key) leave the computer for the list.
    assert!(list_call.contains("i=3") && list_call.contains("h=1"));
    assert!(!list_call.contains(HASH_A) && !list_call.contains(USER));
    assert!(paths.iter().all(|p| p.contains(&format!("y={KEY}"))));
    assert!(load_game_list(&game_list_cache_path(data.path(), 3)).is_some());
}

#[test]
fn nothing_is_sent_for_an_unsupported_console_or_an_unverified_game() {
    let server = server();
    let transport = limited();
    let key = key();
    let client = Client::new(&transport, &key).with_base(&format!("{}/API/", server.origin));
    let data = tempfile::tempdir().unwrap();
    assert_eq!(
        check_game(&client, "PS1", Some(HASH_A), Some(USER), data.path(), NOW).unwrap(),
        CheckOutcome::ConsoleNotSupported
    );
    assert_eq!(
        check_game(&client, "SNES", None, Some(USER), data.path(), NOW).unwrap(),
        CheckOutcome::NotVerified
    );
    assert!(server.requests.lock().unwrap().is_empty());
}

#[test]
fn no_progress_is_asked_without_an_account_or_for_a_game_without_achievements() {
    let server = server();
    let transport = limited();
    let key = key();
    let client = Client::new(&transport, &key).with_base(&format!("{}/API/", server.origin));
    let data = tempfile::tempdir().unwrap();
    let outcome = check_game(&client, "SNES", Some(HASH_A), None, data.path(), NOW).unwrap();
    assert!(matches!(
        outcome,
        CheckOutcome::Recognised { progress: None, .. }
    ));
    let outcome = check_game(&client, "SNES", Some(HASH_B), Some(USER), data.path(), NOW).unwrap();
    assert!(matches!(
        outcome,
        CheckOutcome::Recognised { progress: None, .. }
    ));
    let requests = server.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|r| !r.path.contains("API_GetGameInfoAndUserProgress.php"))
    );
}

#[test]
fn failures_name_the_call_only_never_the_key_or_the_user_name() {
    for status in [401u16, 429, 500] {
        let server = TestServer::start(move |_| Response::status(status));
        let transport = limited();
        let key = key();
        let client = Client::new(&transport, &key).with_base(&format!("{}/API/", server.origin));
        let data = tempfile::tempdir().unwrap();
        let error =
            check_game(&client, "SNES", Some(HASH_A), Some(USER), data.path(), NOW).unwrap_err();
        let shown = format!("{} {:?}", error.message(), error);
        assert!(!shown.contains(KEY), "{status}: key in {shown}");
        assert!(!shown.contains(USER), "{status}: user name in {shown}");
        assert!(!shown.contains("http"), "{status}: address in {shown}");
        if status == 401 {
            assert_eq!(error, LookupError::KeyRefused);
        }
    }
    // A server that is not there: the transport's own error is address-free.
    let transport = limited();
    let key = key();
    let client = Client::new(&transport, &key).with_base("http://127.0.0.1:9/API/");
    let error = client.progress(101, USER).unwrap_err();
    let shown = format!("{} {:?}", error.message(), error);
    assert!(!shown.contains(KEY) && !shown.contains(USER) && !shown.contains("127.0.0.1"));
}

#[test]
fn the_account_keeps_a_plain_user_name_and_refuses_anything_else() {
    let config = tempfile::tempdir().unwrap();
    assert!(load_account(config.path()).is_none());
    save_account(config.path(), USER).unwrap();
    assert_eq!(load_account(config.path()).unwrap().username, USER);
    assert!(save_account(config.path(), "two words").is_err());
    assert!(save_account(config.path(), "").is_err());
    remove_account(config.path()).unwrap();
    assert!(load_account(config.path()).is_none());
    remove_account(config.path()).unwrap();
}

#[test]
fn only_consoles_whose_checksum_is_the_plain_rom_checksum_are_offered() {
    assert_eq!(console_for_platform("SNES"), Some(3));
    assert_eq!(console_for_platform("N64"), Some(2));
    assert_eq!(console_for_platform("PS1"), None);
    assert_eq!(console_for_platform("Saturn"), None);
}
