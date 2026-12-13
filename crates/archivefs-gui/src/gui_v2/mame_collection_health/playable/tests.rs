use super::*;

fn row(set: &str, title: &str, files: SetFiles, missing: &[&str]) -> OverviewRow {
    OverviewRow {
        path: Path::new("/arcade").join(set),
        files,
        missing: missing.iter().map(|name| name.to_string()).collect(),
        ..OverviewRow::named(set, title)
    }
}

fn page(rows: Vec<OverviewRow>) -> Playable {
    let mut page = Playable {
        asked_for_kept: true,
        ..Default::default()
    };
    page.set_result(Shown {
        list: Overview {
            mame: "0.264".into(),
            rows,
            ..Overview::default()
        },
        played: HashSet::new(),
    });
    page
}

fn painted(page: &mut Playable) -> String {
    let context = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1600.0, 1200.0),
        )),
        ..Default::default()
    };
    let output = context.run_ui(input, |ui| page.show(ui, Setup::default));
    format!("{:?}", output.shapes)
}

#[test]
fn files_and_game_are_said_apart_and_found_by_filter_and_title() {
    let mut early = row("early", "Early Kombat", SetFiles::Repairable, &[]);
    early.preliminary = true;
    let mut checked = row("mk2", "Mortal Kombat II", SetFiles::Repairable, &[]);
    checked.verified = Some((Condition::Corrected, String::new()));
    let mut refused = row(
        "umk3",
        "Ultimate Mortal Kombat 3",
        SetFiles::RomsMissing,
        &["u64"],
    );
    refused.verified = Some((Condition::Incomplete, "Files missing: u64".into()));
    let gone = row("gone", "Gone", SetFiles::RomsMissing, &["a", "b", "c", "d"]);
    assert_eq!(
        explain(&early, false),
        "Should be repairable. MAME marks this game as not fully working"
    );
    assert_eq!(
        explain(&checked, true),
        "Repaired for MAME; your files are unchanged. Played in EmuWiz"
    );
    assert_eq!(explain(&refused, false), "Files missing: u64");
    assert_eq!(explain(&gone, false), "Missing ROMs: a, b, c and 1 more");
    assert!(checked.ready() && !early.ready() && !refused.ready());

    let list = Overview {
        rows: vec![early, checked, refused, gone],
        wanted: vec![WantedFile {
            name: "u64".into(),
            size: 4105,
            crc32: "4f425218".into(),
            sets: vec!["umk3".into()],
        }],
        ..Overview::default()
    };
    let played = HashSet::from([list.rows[1].path.clone()]);
    let count = |filter, query: &str| matching(&list, &played, filter, query).len();
    assert_eq!(count(None, "kombat"), 3);
    assert_eq!(count(Some(Filter::Files(SetFiles::Repairable)), ""), 2);
    assert_eq!(count(Some(Filter::Unfinished), ""), 1);
    assert_eq!(count(Some(Filter::CheckedPlayable), ""), 1);
    assert_eq!(count(Some(Filter::CheckedNot), ""), 1);
    assert_eq!(count(Some(Filter::Played), ""), 1);
    assert_eq!(matching(&list, &played, Some(Filter::Wanted(0)), ""), [2]);
    assert_eq!(wanted_line(&list.wanted[0]), "u64: 1 game");
    assert_eq!(
        chip("Should be repairable", (1642, 659)),
        "Should be repairable 1642 (659 not fully working)"
    );
}

#[test]
fn the_page_shows_every_state_and_offers_to_check_what_is_listed() {
    let rows = SetFiles::ALL
        .iter()
        .enumerate()
        .map(|(at, files)| row(&format!("g{at}"), "Game", *files, &[]))
        .collect();
    let text = painted(&mut page(rows));
    assert!(text.contains("1 of 10 games look ready to play with your MAME 0.264"));
    assert!(text.contains("2 sets should be repairable"));
    for files in SetFiles::ALL {
        assert!(text.contains(&format!("{} 1", files.label())), "{files:?}");
    }
    assert!(text.contains("Check these 10 with MAME"));
}

#[test]
fn answers_of_mame_fill_the_list_while_the_check_can_be_paused() {
    let mut page = page(vec![
        row("a", "A", SetFiles::Repairable, &[]),
        row("b", "B", SetFiles::Complete, &[]),
    ]);
    let (send, receive) = mpsc::channel();
    page.check = Some(Check {
        receive,
        cancel: Arc::default(),
        pause: Arc::new(AtomicBool::new(true)),
        done: 0,
        total: 2,
        kept: Instant::now(),
    });
    send.send(Answer::Of(
        "/arcade/a".into(),
        Condition::Corrected,
        String::new(),
    ))
    .unwrap();
    send.send(Answer::Of(
        "/arcade/b".into(),
        Condition::NotChecked,
        String::new(),
    ))
    .unwrap();
    let text = painted(&mut page);
    assert!(text.contains("2 of 2 checked with MAME") && text.contains("Continue"));
    let rows = &page.result.as_ref().unwrap().rows;
    assert!(rows[0].verified_playable());
    assert_eq!(rows[1].verified, None, "could not be asked is no answer");
    assert_eq!(page.counts.checked_playable, 1);
}
