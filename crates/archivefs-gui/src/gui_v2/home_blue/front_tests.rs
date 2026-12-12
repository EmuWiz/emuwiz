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
fn the_hero_picture_decodes_within_the_texture_limit() {
    let image = decode_hero().expect("the bundled picture");
    assert!(image.size[0] <= 2048 && image.size[1] <= 2048);
    assert!(image.size[0] > image.size[1]);
}

#[test]
fn the_hero_leaves_room_for_the_games_below() {
    assert!(hero_height(800.0, true) < 220.0);
    assert!(hero_height(1000.0, false) >= 264.0);
    assert!(hero_height(2400.0, false) <= 380.0);
}
