//! The one "Copy" button for the whole app.
//!
//! A click copies through the app's own clipboard (the route that works on both X11 and
//! Wayland sessions), keeps egui's own copy as a second path, and says plainly whether it
//! worked, so a player is never left guessing. Pages call `copy_button`; the main loop
//! calls `deliver_pending` once per frame.

use eframe::egui;

use crate::ClipboardBackend;
use crate::ui::page_kit as kit;

const REQUEST: &str = "copy-button-request";
/// How long the answer ("Copied") stays next to the button.
const SHOWN_FOR: f64 = 4.0;

#[derive(Clone)]
struct Request {
    button: egui::Id,
    text: String,
}

#[derive(Clone)]
enum Answer {
    Copied,
    Failed(String),
}

/// A button that copies `text` and says whether it worked. Returns true on the frame it was clicked.
pub(super) fn copy_button(ui: &mut egui::Ui, label: &str, text: &str) -> bool {
    let id = ui.make_persistent_id(("copy-button", label, text.len(), text.get(..16)));
    let clicked = kit::secondary_button(ui, label).clicked();
    if clicked {
        ui.ctx().copy_text(text.to_string());
        let request = Request {
            button: id,
            text: text.to_string(),
        };
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::new(REQUEST), request));
        ui.ctx().request_repaint();
    }
    let now = ui.ctx().input(|i| i.time);
    if let Some((answer, at)) = ui.ctx().data(|d| d.get_temp::<(Answer, f64)>(id))
        && now - at < SHOWN_FOR
    {
        let (message, ok) = match &answer {
            Answer::Copied => ("Copied".to_string(), true),
            Answer::Failed(why) => (
                format!("Could not copy ({why}). Select the text and press Ctrl+C instead."),
                false,
            ),
        };
        ui.label(egui::RichText::new(message).size(kit::SMALL).color(if ok {
            egui::Color32::from_rgb(0x6e, 0xe7, 0xb7)
        } else {
            egui::Color32::from_rgb(0xff, 0xb4, 0x54)
        }));
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
    }
    clicked
}

/// Writes a pending copy to the clipboard and records the answer for its button.
pub(super) fn deliver_pending(ctx: &egui::Context) {
    if ctx
        .data(|d| d.get_temp::<Request>(egui::Id::new(REQUEST)))
        .is_none()
    {
        return;
    }
    thread_local! {
        static CLIPBOARD: std::cell::RefCell<Option<crate::NativeClipboard>> = const { std::cell::RefCell::new(None) };
    }
    CLIPBOARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        let clipboard = slot.get_or_insert_with(crate::NativeClipboard::new);
        deliver_with(ctx, clipboard);
    });
}

fn deliver_with(ctx: &egui::Context, clipboard: &mut dyn ClipboardBackend) {
    let id = egui::Id::new(REQUEST);
    let Some(request) = ctx.data(|d| d.get_temp::<Request>(id)) else {
        return;
    };
    ctx.data_mut(|d| d.remove::<Request>(id));
    let answer = match clipboard.set_text(request.text) {
        Ok(()) => Answer::Copied,
        Err(why) => Answer::Failed(short_reason(&why)),
    };
    let now = ctx.input(|i| i.time);
    ctx.data_mut(|d| d.insert_temp(request.button, (answer, now)));
    ctx.request_repaint();
}

/// A short, safe reason: the first sentence, capped, never the copied text.
fn short_reason(why: &str) -> String {
    let first = why.split(['.', '\n']).next().unwrap_or("").trim();
    if first.is_empty() {
        "the clipboard is not available".into()
    } else {
        first.chars().take(80).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ClipboardTextStatus;

    struct Fake(Result<(), String>, Vec<String>);
    impl ClipboardBackend for Fake {
        fn get_text_status(&mut self) -> ClipboardTextStatus {
            ClipboardTextStatus::Empty
        }
        fn set_text(&mut self, text: String) -> Result<(), String> {
            self.1.push(text);
            self.0.clone()
        }
    }

    #[test]
    fn a_request_reaches_the_clipboard_once_and_the_answer_is_kept() {
        let ctx = egui::Context::default();
        let mut ok = Fake(Ok(()), vec![]);
        let id = egui::Id::new("b");
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new(REQUEST),
                Request {
                    button: id,
                    text: "800C3404 0002".into(),
                },
            )
        });
        deliver_with(&ctx, &mut ok);
        deliver_with(&ctx, &mut ok);
        assert_eq!(
            ok.1,
            vec!["800C3404 0002".to_string()],
            "written once, then nothing pending"
        );
        assert!(matches!(
            ctx.data(|d| d.get_temp::<(Answer, f64)>(id)),
            Some((Answer::Copied, _))
        ));
        let mut bad = Fake(
            Err("clipboard backend not initialised. details".into()),
            vec![],
        );
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new(REQUEST),
                Request {
                    button: id,
                    text: "x".into(),
                },
            )
        });
        deliver_with(&ctx, &mut bad);
        match ctx.data(|d| d.get_temp::<(Answer, f64)>(id)) {
            Some((Answer::Failed(why), _)) => assert_eq!(why, "clipboard backend not initialised"),
            _ => panic!("a failure must be recorded so the button can say so"),
        }
    }

    #[test]
    fn a_failure_never_repeats_the_copied_text() {
        assert_eq!(short_reason(""), "the clipboard is not available");
        assert!(!short_reason("could not open: secret-looking-text. more").contains("more"));
    }
}
