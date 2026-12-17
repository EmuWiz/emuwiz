//! Test real page reachability without enlarging the viewport or accepting
//! text painted outside its clip rectangle.
use super::*;

#[test]
fn egui_id_shift_diagnostic_uses_an_unbounded_clip_in_debug_builds() {
    let context = egui::Context::default();
    let size = [1024.0, 600.0];
    let render = |skip| {
        context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(size[0], size[1]),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    ui.skip_ahead_auto_ids(skip);
                    ui.label("Synthetic loading/content transition");
                });
            },
        )
    };
    render(0);
    let diagnostic = render(1);
    assert_eq!(
        diagnostic
            .shapes
            .iter()
            .any(|shape| shape.clip_rect == egui::Rect::EVERYTHING),
        cfg!(debug_assertions)
    );
    #[cfg(debug_assertions)]
    context.style_mut(|style| style.debug.warn_if_rect_changes_id = false);
    let application = render(0);
    assert_viewport_is(&context, &application, size);
}

pub(super) fn wheel_gesture(context: &egui::Context, app: &mut App, size: [f32; 2], delta: f32) {
    // A complete touch gesture applies its delta directly. A lone Move with
    // a large delta is smoothed across later frames, including pointer clicks.
    for phase in [
        egui::TouchPhase::Start,
        egui::TouchPhase::Move,
        egui::TouchPhase::End,
    ] {
        frame_with(
            context,
            app,
            size,
            vec![
                egui::Event::PointerMoved(egui::pos2(size[0] - 100.0, size[1] - 100.0)),
                egui::Event::MouseWheel {
                    phase,
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(
                        0.0,
                        if phase == egui::TouchPhase::Move {
                            delta
                        } else {
                            0.0
                        },
                    ),
                    modifiers: Default::default(),
                },
            ],
        );
    }
}

pub(in crate::gui_v2) fn visible_text(output: &egui::FullOutput, wanted: &str) -> bool {
    fn contains(shape: &egui::Shape, clip: egui::Rect, wanted: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => {
                text.galley.text().contains(wanted)
                    && clip.contains_rect(egui::Rect::from_min_size(text.pos, text.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| contains(shape, clip, wanted)),
            _ => false,
        }
    }
    output
        .shapes
        .iter()
        .any(|shape| contains(&shape.shape, shape.clip_rect, wanted))
}

pub(in crate::gui_v2) fn scroll_to_text(
    context: &egui::Context,
    app: &mut App,
    size: [f32; 2],
    wanted: &str,
) -> egui::FullOutput {
    // Check application clips as in release builds, not egui's unbounded
    // ID-shift diagnostic overlay (proved by the test above).
    #[cfg(debug_assertions)]
    context.style_mut(|style| style.debug.warn_if_rect_changes_id = false);
    frame(context, app, size);
    wheel_gesture(context, app, size, 10000.0);
    for _ in 0..40 {
        let output = frame(context, app, size);
        assert_viewport_is(context, &output, size);
        if visible_text(&output, wanted) {
            return output;
        }
        wheel_gesture(context, app, size, -120.0);
    }
    panic!(
        "{wanted} never became visible at {size:?}: {:?}",
        text(&frame(context, app, size))
    );
}

#[test]
fn organise_my_games_reaches_its_last_results_section_from_the_page() {
    // RC 72d9abda: the results sat in a scroll area nested inside the page
    // scroll and only got the viewport left below the page text, so turning
    // the wheel over the page stopped before the Probable rows. Scroll the way
    // a user does, with the pointer in the middle of the page.
    use archivefs_core::folder_platform_check::{Finding, Tier};
    let finding = |id: i64, tier: Tier| Finding {
        archive_id: id,
        title: format!("Game {id}"),
        path: format!("/library/nes/Game {id}.gbc").into(),
        folder: "/library/nes".into(),
        assigned: "NES".into(),
        assigned_source: Some("folder_alias".into()),
        tier,
        detected: "Game Boy".into(),
        lines: vec!["Catalogue X version 1: entry \"E\", SHA-1 ab.".into()],
        has_unh: false,
    };
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Tool(super::super::routes::ToolPage::FolderCheck);
    app.folder_check.findings = vec![
        finding(1, Tier::Confirmed),
        finding(2, Tier::Confirmed),
        finding(3, Tier::Confirmed),
        finding(4, Tier::Probable),
        finding(5, Tier::Probable),
    ];
    let size = [1280.0, 720.0];
    let wanted = "Probable (heuristic) (2)";
    #[cfg(debug_assertions)]
    context.style_mut(|style| style.debug.warn_if_rect_changes_id = false);
    let middle = egui::pos2(size[0] / 2.0, size[1] / 2.0);
    for _ in 0..40 {
        let output = frame(&context, &mut app, size);
        assert_viewport_is(&context, &output, size);
        if visible_text(&output, wanted) {
            return;
        }
        for phase in [
            egui::TouchPhase::Start,
            egui::TouchPhase::Move,
            egui::TouchPhase::End,
        ] {
            let delta = if phase == egui::TouchPhase::Move {
                -120.0
            } else {
                0.0
            };
            frame_with(
                &context,
                &mut app,
                size,
                vec![
                    egui::Event::PointerMoved(middle),
                    egui::Event::MouseWheel {
                        phase,
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, delta),
                        modifiers: Default::default(),
                    },
                ],
            );
        }
    }
    panic!("{wanted} never became visible scrolling the page at {size:?}");
}
