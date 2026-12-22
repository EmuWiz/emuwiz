use super::*;
use archivefs_core::cheat_finder::cheat_store::{KIND_FREEZE, SavedCheat, Stage};
use archivefs_core::cheat_finder::native_export::{self, GAME_BOY_PROFILE, RetroArchTarget};

pub(in crate::gui_v2) fn cheat(name: &str, address: u32) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        description: String::new(),
        stage: Stage::BehaviourVerified,
        evidence: "seen here".into(),
        profile: GAME_BOY_PROFILE.into(),
        region: "RAM 0xc000-0xcfff".into(),
        address,
        ty: "u8".into(),
        value: 2,
        kind: KIND_FREEZE.into(),
        enabled: false,
        core_sha256: "ab".repeat(32),
        saved_at: 1,
        carried: None,
        also_verified: Vec::new(),
        more: Vec::new(),
    }
}

pub(in crate::gui_v2) fn export(dir: &Path, run: &str, at: u64, cheats: &[SavedCheat]) -> PathBuf {
    let target = RetroArchTarget {
        rule: native_export::rule_for(GAME_BOY_PROFILE).unwrap(),
        cheat_root: dir.join("cheats"),
        core_file: None,
        cores: Vec::new(),
        applies_on_load: None,
    };
    std::fs::create_dir_all(&target.cheat_root).unwrap();
    let plan = native_export::plan(
        cheats,
        Path::new("/g/G.gb"),
        &target,
        Some(&"ab".repeat(32)),
    )
    .unwrap();
    let copies = dir.join("data/cheat-exports/retroarch");
    std::fs::create_dir_all(&copies).unwrap();
    let source = copies.join(format!("{run}.cht"));
    std::fs::write(&source, &plan.text).unwrap();
    let out = native_export::install(
        &plan,
        &source,
        &"ef".repeat(32),
        &dir.join("data"),
        run,
        at,
        true,
        &|_| Ok(()),
    )
    .unwrap();
    assert!(out.run.entries[0].applied);
    plan.destination
}

/// The section on its own page, driven by real pointer events.
struct Page {
    state: State,
    ctx: egui::Context,
}

impl Page {
    fn new(dir: &Path, idle: fn(&Path) -> Result<(), String>) -> Self {
        let mut page = Self {
            state: State {
                test_source: Some(Source {
                    applies_on_load: None,
                    cores: Vec::new(),
                    reads_folder: |_, _| Ok(()),
                    data_dir: dir.join("data"),
                    // Undo must not need RetroArch's folder of today.
                    target_root: Err("another RetroArch is selected".into()),
                    idle,
                }),
                ..State::default()
            },
            ctx: egui::Context::default(),
        };
        page.settle();
        page
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Rect)> {
        fn texts(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(t) => out.push((
                    t.galley.text().to_string(),
                    egui::Rect::from_min_size(t.pos, t.galley.size()),
                )),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let state = &mut self.state;
        let output = self.ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 1400.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    state.poll(ui.ctx());
                    state.ensure_fresh(ui.ctx(), false);
                    state.show(ui);
                });
            },
        );
        let mut out = Vec::new();
        output.shapes.iter().for_each(|s| texts(&s.shape, &mut out));
        out
    }

    fn settle(&mut self) {
        for _ in 0..400 {
            self.frame(Vec::new());
            let s = &self.state;
            if s.loading.is_none() && s.undoing.is_none() && s.loaded_at.is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("never settled");
    }

    fn shows(&mut self, part: &str) -> bool {
        self.frame(Vec::new())
            .iter()
            .any(|(t, _)| t.replace('\n', " ").contains(part))
    }

    fn press(&mut self, label: &str) {
        let all = self.frame(Vec::new());
        let at = all
            .iter()
            .find(|(t, _)| t == label)
            .unwrap_or_else(|| panic!("{label} not drawn: {all:?}"))
            .1
            .center();
        for pressed in [true, false] {
            self.frame(vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        self.settle();
    }
}

#[test]
fn an_update_is_undone_from_history_after_a_confirmation() {
    let d = tempfile::tempdir().unwrap();
    let one = cheat("Level time held", 0xcfe1);
    let dest = export(d.path(), "run-1", 5, std::slice::from_ref(&one));
    let first = std::fs::read(&dest).unwrap();
    export(
        d.path(),
        "run-2",
        6,
        &[one, cheat("Tribesmen held", 0xc100)],
    );
    let updated = std::fs::read(&dest).unwrap();
    let mut h = Page::new(d.path(), |_| Ok(()));
    assert!(h.shows("• \"Tribesmen held\" was added."));
    // Only the newest can be undone; asking changes nothing.
    h.press("Undo…");
    assert_eq!(std::fs::read(&dest).unwrap(), updated);
    h.press("Keep it");
    h.press("Undo…");
    h.press("Yes, undo it");
    assert_eq!(std::fs::read(&dest).unwrap(), first);
    assert!(matches!(h.state.notice, Some((_, Ok(_)))));
    h.press("Undo…");
    h.press("Yes, undo it");
    assert!(!dest.exists());
}

#[test]
fn a_changed_file_or_a_running_retroarch_is_explained_and_left_alone() {
    let d = tempfile::tempdir().unwrap();
    let dest = export(d.path(), "run-1", 5, &[cheat("Level time held", 0xcfe1)]);
    let before = std::fs::read(&dest).unwrap();
    let mut h = Page::new(d.path(), |_| {
        Err(archivefs_core::cheat_finder::running_guard::RUNNING.into())
    });
    h.press("Undo…");
    h.press("Yes, undo it");
    assert!(h.shows("Close RetroArch, then try again"));
    assert_eq!(std::fs::read(&dest).unwrap(), before);
    // Edited by hand: no Undo button, and why.
    let edited = String::from_utf8(before)
        .unwrap()
        .replace("= \"2\"", "= \"3\"");
    std::fs::write(&dest, &edited).unwrap();
    h.press("Refresh cheat files");
    assert!(!h.shows("Undo…"));
    assert!(h.shows("was changed."));
    assert!(!h.shows("RetroArch is running"));
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), edited);
}

/// Tests never read the real profile.
#[test]
fn without_a_test_source_nothing_is_read_or_drawn() {
    let mut state = State::default();
    state.ensure_fresh(&egui::Context::default(), true);
    assert!(!state.is_loading() && state.is_empty());
}
