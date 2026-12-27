use super::*;

fn wait(state: &mut State) {
    for _ in 0..1000 {
        state.poll();
        if state.job.is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the work did not end");
}

/// Look, remove and Undo through the page's own state: only the ticked
/// folders go, a folder directly in the library is not ticked beforehand, and
/// games and saves stay.
#[test]
fn only_the_ticked_empty_folders_go_and_undo_puts_them_back() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    for name in ["nes/old/inner", "snes", "psx/saves", "gb"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
    }
    std::fs::write(root.join("gb/game.gb"), b"game").unwrap();
    std::fs::write(root.join("nes/game.nes"), b"game").unwrap();
    let ctx = egui::Context::default();
    let mut state = State {
        fixed: Some((vec![root.clone()], Vec::new(), temp.path().join("journal"))),
        ..State::default()
    };
    state.look(&ctx);
    wait(&mut state);
    assert!(
        root.join("nes/old/inner").is_dir(),
        "looking changes nothing"
    );
    let snes = std::fs::canonicalize(root.join("snes")).unwrap();
    assert!(!state.chosen.contains(&snes));
    assert_eq!(state.chosen.len(), 2, "{:?}", state.chosen);

    state.remove(&ctx);
    wait(&mut state);
    assert!(!root.join("nes/old").exists(), "{:?}", state.message);
    for stays in ["snes", "psx/saves", "gb/game.gb", "nes/game.nes"] {
        assert!(root.join(stays).exists(), "{stays}");
    }

    let id = last_removal(&state.removals).unwrap().id.clone();
    state.undo(&ctx, id);
    wait(&mut state);
    assert!(root.join("nes/old/inner").is_dir(), "{:?}", state.message);
    assert!(last_removal(&state.removals).is_none());
}

/// Opening the page looks at nothing by itself, and Repair & Recovery lists it.
#[test]
fn the_page_is_on_repair_and_recovery_and_starts_nothing_by_itself() {
    use super::super::routes::{FeatureFamily, family_children};
    assert!(
        family_children(FeatureFamily::ProblemsRepair)
            .iter()
            .any(|action| action.route == Route::EmptyFolders)
    );
    let ctx = egui::Context::default();
    let mut state = State::default();
    let _ = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut state));
    });
    assert!(state.job.is_none() && state.found.is_none());
}
