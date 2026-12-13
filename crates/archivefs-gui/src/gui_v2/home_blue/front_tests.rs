use super::front::*;

#[test]
fn figures_are_grouped_in_thousands() {
    for (number, words) in [(0, "0"), (999, "999"), (1000, "1,000"), (13829, "13,829")] {
        assert_eq!(grouped(number), words);
    }
    assert_eq!(grouped(1_234_567), "1,234,567");
}

#[test]
fn played_times_are_coarse_and_a_future_time_says_nothing() {
    const HOUR: i64 = 3600;
    let now = 1_000 * HOUR * 24;
    for (age, words) in [
        (20, "just now"),
        (5 * 60, "5m ago"),
        (2 * HOUR, "2h ago"),
        (25 * HOUR, "Yesterday"),
        (50 * HOUR, "2 days ago"),
        (24 * HOUR * 90, "3 months ago"),
    ] {
        assert_eq!(played_ago(now - age, now).as_deref(), Some(words));
    }
    assert_eq!(played_ago(now + 60, now), None);
}

#[test]
fn retroarch_games_keep_their_order_and_have_no_invented_time() {
    let games = played_games(&[], &[7, 3, 7]);
    assert_eq!(
        games,
        [
            PlayedGame { id: 7, at: None },
            PlayedGame { id: 3, at: None }
        ]
    );
}

#[test]
fn the_bundled_pictures_decode_within_the_texture_limit() {
    for bytes in [HERO, WIZZY] {
        let image = decode_art(bytes).expect("a bundled picture");
        assert!(image.size.iter().all(|side| *side <= 2048));
    }
    // Mr Wizzy stands on a clear background.
    let wizzy = decode_art(WIZZY).unwrap();
    assert!(wizzy.pixels.iter().any(|pixel| pixel.a() == 0));
    assert_eq!(wizzy.size, [543, 400]);
}

/// Times come only from sessions EmuWiz recorded, newest first. A launch that
/// never started and a game play history hides are not shown as played.
#[test]
fn recorded_sessions_give_the_time_and_hidden_or_failed_ones_are_left_out() {
    use super::super::save_continuity_page::load;
    use archivefs_core::save_continuity::session::{
        ProcessTable, SessionGame, SessionJournal, SessionLaunch,
    };
    struct Nothing;
    impl ProcessTable for Nothing {
        fn start_ticks(&self, _pid: u32) -> Option<u64> {
            None
        }
    }
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("save-continuity");
    let journal = SessionJournal::open(&root, "dev").unwrap();
    let request = |id| {
        let game = SessionGame {
            library_id: Some(id),
            title: format!("Game {id}"),
            ..Default::default()
        };
        journal
            .request(game, SessionLaunch::default(), vec![])
            .unwrap()
    };
    let started = |id| {
        let record = request(id);
        journal
            .mark_started(&record.session_id, 71, &Nothing)
            .unwrap();
    };
    started(5);
    started(9);
    started(5);
    let failed = request(4);
    journal
        .mark_never_started(&failed.session_id, "no emulator")
        .unwrap();

    let mut sessions = load(&root).sessions;
    let games = played_games(&sessions, &[9, 2]);
    assert_eq!(
        games.iter().map(|game| game.id).collect::<Vec<_>>(),
        [5, 9, 2]
    );
    assert!(games[0].at.is_some() && games[1].at.is_some());
    assert_eq!(games[2].at, None);
    for session in &mut sessions {
        session.game_shown = false;
    }
    assert!(played_games(&sessions, &[]).is_empty());
}

#[test]
fn the_hero_leaves_room_for_the_games_below() {
    assert!(hero_height(800.0, true) < 220.0);
    assert!(hero_height(1000.0, false) >= 250.0);
    assert!(hero_height(2400.0, false) <= 310.0);
}

/// Files of one name are one game; regions, versions and editions are not.
#[test]
fn only_files_of_the_same_name_share_a_card() {
    let same = |a: &str, b: &str| edition_name(a) == edition_name(b);
    assert!(same("CloudRacers_v1.0.hdf", "CloudRacers_v1.0"));
    assert!(same("Moss Kingdom (USA).md", "Moss Kingdom (USA)"));
    for (a, b) in [
        ("Moss Kingdom (USA)", "Moss Kingdom (Japan)"),
        ("CloudRacers_v1.0", "CloudRacers_v1.1"),
        ("CloudRacers_v1.0", "CloudRacers_v1.0_AGA"),
        ("Moss Kingdom", "Moss Kingdom 2"),
        ("Moss Kingdom (Rev A).bin", "Moss Kingdom.bin"),
    ] {
        assert!(!same(a, b), "{a} / {b}");
    }
}

#[test]
fn home_calls_storage_unavailable_only_when_it_is_known_to_be() {
    use archivefs_core::catalogue_health::{FolderFinding, FolderState};
    let of = |state| FolderFinding {
        folder: "/games".into(),
        state,
    };
    let found = [
        (of(FolderState::Away), 1200),
        (of(FolderState::FolderEmpty), 5),
    ];
    assert_eq!(storage_title(&found), "Unavailable storage: 1,200 games");
    assert!(!storage_title(&found[1..]).contains("navailable"));
    let empty = storage_line(&found[1].0, 5);
    assert!(
        empty.contains("5 games") && empty.contains("is connected"),
        "{empty}"
    );
    assert!(storage_line(&of(FolderState::Uncertain), 1).contains("cannot tell"));
}
