use super::*;
use std::fs;

fn game(id: i64, path: &str) -> Candidate {
    Candidate {
        id,
        content: PathBuf::from(path),
        members: Vec::new(),
    }
}

#[test]
fn a_state_named_after_the_archive_member_matches_its_archive() {
    // RetroArch ran a staged copy of the member, so the state carries the
    // member's name, not the archive's.
    let mut zipped = game(4, "/roms/Sonic Collection.zip");
    zipped.members = vec!["Sonic The Hedgehog (USA).md".into()];
    let other = game(5, "/roms/Streets of Rage.zip");
    let state = Path::new("/states/Sonic The Hedgehog (USA).state1");
    assert_eq!(
        match_state(state, &[zipped.clone(), other.clone()]),
        FilenameMatch::Unique(4)
    );
    // Without the member name the state is simply unmatched, never guessed.
    zipped.members.clear();
    assert_eq!(
        match_state(state, &[zipped, other]),
        FilenameMatch::Unmatched
    );
}

#[test]
fn retroarch_state_names_give_the_game_name() {
    assert_eq!(retroarch_state_stem("Zelda.state"), Some("Zelda"));
    assert_eq!(retroarch_state_stem("Zelda.state3"), Some("Zelda"));
    assert_eq!(retroarch_state_stem("Zelda.state123"), Some("Zelda"));
    assert_eq!(retroarch_state_stem("Zelda.state.auto"), Some("Zelda"));
    assert_eq!(retroarch_state_stem("Zel.da.state1"), Some("Zel.da"));
    assert_eq!(retroarch_state_stem("Zelda.state1234"), None);
    assert_eq!(retroarch_state_stem("Zelda.statex"), None);
    assert_eq!(retroarch_state_stem("Zelda.srm"), None);
    assert_eq!(retroarch_state_stem(".state"), None);
}

#[test]
fn a_unique_name_matches_and_several_games_are_ambiguous() {
    let games = [
        game(1, "/roms/gb/Zelda.gb"),
        game(2, "/roms/gbc/Zelda.gbc"),
        game(3, "/roms/gb/Tetris.gb"),
    ];
    assert_eq!(
        match_state(Path::new("/states/Gambatte/Tetris.state2"), &games),
        FilenameMatch::Unique(3)
    );
    assert_eq!(
        match_state(Path::new("/states/Zelda.state"), &games),
        FilenameMatch::Ambiguous(vec![1, 2])
    );
    assert_eq!(
        match_state(Path::new("/states/Mario.state"), &games),
        FilenameMatch::Unmatched
    );
    // A battery save is named after its game like a state is (since #1088).
    assert_eq!(
        match_state(Path::new("/states/Zelda.srm"), &games),
        FilenameMatch::Ambiguous(vec![1, 2])
    );
    assert_eq!(
        match_state(Path::new("/states/Mario.srm"), &games),
        FilenameMatch::Unmatched
    );
}

#[test]
fn a_content_folder_narrows_but_never_widens() {
    let games = [game(1, "/roms/gb/Zelda.gb"), game(2, "/roms/gbc/Zelda.gbc")];
    // Sorted by content folder: only the game in a folder of that name.
    assert_eq!(
        match_state(Path::new("/states/gbc/Zelda.state1"), &games),
        FilenameMatch::Unique(2)
    );
    // A folder no candidate is in (a core folder) narrows nothing.
    assert_eq!(
        match_state(Path::new("/states/Gambatte/Zelda.state1"), &games),
        FilenameMatch::Ambiguous(vec![1, 2])
    );
    // Another game's folder never adds that game.
    let one = [game(1, "/roms/gb/Zelda.gb"), game(5, "/roms/gbc/Other.gbc")];
    assert_eq!(
        match_state(Path::new("/states/gbc/Zelda.state1"), &one),
        FilenameMatch::Unique(1)
    );
}

#[test]
fn a_chosen_game_is_remembered_changed_and_forgotten() {
    let t = tempfile::tempdir().unwrap();
    let state = t.path().join("Zelda.state");
    fs::write(&state, b"state").unwrap();
    let games = [game(1, "/roms/gb/Zelda.gb"), game(2, "/roms/gbc/Zelda.gbc")];
    let path = t.path().join("data/state-associations.json");
    let mut chosen = Associations::load(&path);
    assert_eq!(
        chosen.game_for(&state, &games),
        FilenameMatch::Ambiguous(vec![1, 2])
    );
    chosen.choose(&state, 2);
    chosen.save(&path).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // Remembered after a restart, and correctable.
    let mut again = Associations::load(&path);
    assert_eq!(again.game_for(&state, &games), FilenameMatch::Unique(2));
    again.choose(&state, 1);
    assert_eq!(again.game_for(&state, &games), FilenameMatch::Unique(1));
    // A choice for a game no longer in the library, or a state that is gone,
    // falls back to the file name.
    assert_eq!(
        again.game_for(&state, &games[1..]),
        FilenameMatch::Unique(2)
    );
    let gone = t.path().join("Gone.state");
    again.choose(&gone, 1);
    assert_eq!(again.game_for(&gone, &games), FilenameMatch::Unmatched);
    assert!(again.forget(&state));
    assert_eq!(
        again.game_for(&state, &games),
        FilenameMatch::Ambiguous(vec![1, 2])
    );
}

#[test]
fn a_linked_or_broken_choices_file_is_no_choices() {
    let t = tempfile::tempdir().unwrap();
    let real = t.path().join("real.json");
    fs::write(
        &real,
        br#"{"format_version":1,"states":{"/s/Zelda.state":2}}"#,
    )
    .unwrap();
    assert_eq!(Associations::load(&real).states.len(), 1);
    let link = t.path().join("link.json");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(Associations::load(&link).states.is_empty());
    let broken = t.path().join("broken.json");
    fs::write(&broken, b"{not json").unwrap();
    assert!(Associations::load(&broken).states.is_empty());
}

#[test]
fn a_battery_save_is_matched_by_its_name_like_a_state() {
    let banjo = game(1, "/roms/n64/Banjo-Kazooie (U) [!].z64");
    let other = game(2, "/roms/n64/Yoshi's Story (U) [!].z64");
    let save = Path::new("/saves/Banjo-Kazooie (U) [!].srm");
    assert_eq!(
        match_state(save, &[banjo.clone(), other.clone()]),
        FilenameMatch::Unique(1)
    );
    // Not a RetroArch save or state name: nothing to match.
    assert_eq!(
        match_state(Path::new("/saves/notes.txt"), &[banjo, other]),
        FilenameMatch::Unmatched
    );
    assert_eq!(retroarch_save_stem("A Game.SRM"), Some("A Game"));
    assert_eq!(retroarch_save_stem(".srm"), None);
}

#[test]
fn likely_matches_ignore_tags_and_punctuation_but_never_guess_across_games() {
    let games = vec![
        (1, "Banjo-Kazooie (Europe) (En,Fr,De)".to_string()),
        (2, "Banjo-Tooie (USA)".to_string()),
        (3, "banjo kazooie [!]".to_string()),
    ];
    let save = Path::new("/saves/Banjo-Kazooie (U) [!].srm");
    assert_eq!(likely_games(save, &games), vec![1, 3]);
    assert!(likely_games(Path::new("/saves/Other.srm"), &games).is_empty());
    assert!(likely_games(Path::new("/saves/(U).srm"), &games).is_empty());
    assert_eq!(plain_name("Yoshi's Story (U) [!]"), "yoshisstory");
}
