use super::*;

fn game(at: &str, kept: &[&str]) -> Earlier {
    Earlier {
        receipt: "r".into(),
        was_at: at.into(),
        record: Some(7),
        collections: vec!["Favourites".into()],
        details: false,
        kept: kept.iter().map(PathBuf::from).collect(),
        passed_to: None,
    }
}

fn copy(at: &str) -> Copy {
    ("r".into(), at.into())
}

/// Nothing is ticked beforehand, and where several copies are the same the
/// person says which one.
#[test]
fn a_game_goes_only_where_it_was_ticked_and_its_copy_is_clear() {
    let mut state = State {
        found: vec![
            game("/g/one.nes", &["/g/a.nes"]),
            game("/g/two.nes", &["/g/a.nes", "/g/b.nes"]),
            game("/g/none.nes", &[]),
        ],
        ..State::default()
    };
    assert_eq!(chosen(&state), []);
    for at in ["/g/one.nes", "/g/two.nes", "/g/none.nes"] {
        state.ticked.insert(copy(at));
    }
    let to =
        |state: &State| -> Vec<PathBuf> { chosen(state).into_iter().map(|one| one.kept).collect() };
    assert_eq!(to(&state), [PathBuf::from("/g/a.nes")]);
    state.heirs.insert(copy("/g/two.nes"), "/g/b.nes".into());
    assert_eq!(
        to(&state),
        [PathBuf::from("/g/a.nes"), PathBuf::from("/g/b.nes")]
    );
    // One that is done already is not done again.
    state.found[0].passed_to = Some("/g/a.nes".into());
    assert_eq!(to(&state), [PathBuf::from("/g/b.nes")]);
}

#[test]
fn what_a_copy_has_and_what_was_done_is_said() {
    let mut one = game("/g/one.nes", &["/g/a.nes"]);
    one.details = true;
    assert_eq!(has(&one, 2), "Favourites, game details, played 2 times");
    let work = Work::PassOn(Vec::new());
    let refused = vec![(one.was_at.clone(), "the kept copy is not the same".into())];
    let (message, settled) = told(
        &work,
        &Ok(Passed {
            done: 1,
            refused: refused.clone(),
            stopped: false,
        }),
    );
    assert!(message.contains("1 game now shown with the copy that stayed"));
    assert!(message.contains("one.nes was left as it is: the kept copy is not the same."));
    assert!(matches!(settled, Settled::Done));
    let (message, settled) = told(
        &work,
        &Ok(Passed {
            done: 0,
            refused,
            stopped: false,
        }),
    );
    assert!(message.starts_with("Nothing was changed."));
    assert!(matches!(settled, Settled::Failed(_)));
}
