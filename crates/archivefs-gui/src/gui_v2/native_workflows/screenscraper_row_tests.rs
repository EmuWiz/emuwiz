//! The Blue window holds no live library records, so the ScreenScraper
//! "Apply" for one game must work from the library row.

use super::*;

fn page_text(workflows: &mut NativeWorkflows) -> String {
    let ctx = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 720.0),
        )),
        ..Default::default()
    };
    let mut activity = Activity::default();
    let mut text = String::new();
    for _ in 0..2 {
        let output = ctx.run(input.clone(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                workflows.show_metadata_tools(
                    ui,
                    Some((
                        7,
                        Path::new("/games/Super Example (USA).sfc"),
                        "Super Example",
                        Some("SNES"),
                    )),
                    &mut activity,
                );
            });
        });
        text.clear();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut text);
        }
    }
    text
}

fn collect(shape: &egui::Shape, text: &mut String) {
    match shape {
        egui::Shape::Text(shape) => {
            text.push_str(&shape.galley.text());
            text.push('\n');
        }
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|inner| collect(inner, text)),
        _ => {}
    }
}

/// Without a live record the page used to say "Loading the selected game's
/// provider-safe metadata identity…" for ever. It now offers the lookup.
#[test]
fn with_no_live_record_the_enrichment_is_offered_not_loading_for_ever() {
    let ctx = egui::Context::default();
    let mut workflows = NativeWorkflows::new(ctx);
    let text = page_text(&mut workflows);
    assert!(
        text.contains("Enrich metadata"),
        "the lookup is offered: {text}"
    );
    assert!(
        !text.contains("Loading the selected game"),
        "no endless loading line: {text}"
    );
}
