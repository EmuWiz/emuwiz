//! "Why are few or none ready?": the reasons a page holds games back,
//! grouped with a count, a plain sentence and one action each. The page
//! hands over a plain list ([`ReasonGroup`]); nothing here knows what the
//! kinds mean, so the Rename page, Identify Games and Wizzy can all use it.
//! The groups are made once on a worker and kept; [`show`] only draws them.
// Used by the Rename page once its slot is named; until then only tests call it.
#![allow(dead_code)]

use eframe::egui;

use crate::ui::theme;

/// One reason and what to do about it. `action` is an opaque id the page
/// understands (a route, "choose a catalogue", a title-only change); it is
/// handed back when the button is pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReasonGroup {
    pub kind: String,
    pub count: usize,
    /// A whole sentence without the count: "already exist under the
    /// catalogue name".
    pub sentence: String,
    /// True for games that are fine as they are (already correctly named):
    /// counted and shown apart, never as something to act on.
    pub needs_nothing: bool,
    /// ONE action that applies to the whole group at once (through the
    /// page's own confirm and Undo), never one per game.
    pub action: Option<ReasonButton>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReasonButton {
    pub label: String,
    pub id: String,
    /// False while the action is not connected yet: drawn, never clickable.
    pub enabled: bool,
}

/// Largest first, ties by kind, groups with nothing in them dropped.
pub(super) fn ordered(mut groups: Vec<ReasonGroup>) -> Vec<ReasonGroup> {
    groups.retain(|group| group.count > 0);
    groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.kind.cmp(&b.kind)));
    groups
}

fn thousands(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// "0 of 1,714 can be done now. Already correctly named: 371. Need
/// attention: 1,129 have no verified name, 212 …". None when nothing is held
/// back or there is nothing to say.
pub(super) fn headline(ready: usize, total: usize, groups: &[ReasonGroup]) -> Option<String> {
    let held: usize = groups.iter().map(|group| group.count).sum();
    if total == 0 || held == 0 {
        return None;
    }
    let fine: usize = groups
        .iter()
        .filter(|group| group.needs_nothing)
        .map(|group| group.count)
        .sum();
    let attention: Vec<String> = groups
        .iter()
        .filter(|group| !group.needs_nothing)
        .map(|group| format!("{} {}", thousands(group.count), group.sentence))
        .collect();
    let mut line = format!(
        "{} of {} can be done now.",
        thousands(ready),
        thousands(total)
    );
    if fine > 0 {
        line.push_str(&format!(" Already correctly named: {}.", thousands(fine)));
    }
    if !attention.is_empty() {
        line.push_str(&format!(" Need attention: {}.", attention.join(", ")));
    }
    Some(line)
}

/// Draws the groups, one line each with its button. Returns the id of the
/// action pressed, if any.
pub(super) fn show(
    ui: &mut egui::Ui,
    ready: usize,
    total: usize,
    groups: &[ReasonGroup],
) -> Option<String> {
    let line = headline(ready, total, groups)?;
    let mut pressed = None;
    ui.label(egui::RichText::new(line).strong());
    // Games that need attention first; the ones that need nothing last.
    let (fine, attention): (Vec<&ReasonGroup>, Vec<&ReasonGroup>) =
        groups.iter().partition(|group| group.needs_nothing);
    for group in attention.into_iter().chain(fine) {
        ui.horizontal_wrapped(|ui| {
            let text = if group.needs_nothing {
                format!(
                    "Already correctly named: {} (nothing to do)",
                    thousands(group.count)
                )
            } else {
                format!("{} {}", thousands(group.count), group.sentence)
            };
            ui.label(
                egui::RichText::new(text)
                    .size(theme::METADATA_SIZE)
                    .color(theme::SECONDARY_TEXT),
            );
            if !group.needs_nothing
                && let Some(button) = &group.action
                && ui
                    .add_enabled(button.enabled, egui::Button::new(&button.label))
                    .clicked()
            {
                pressed = Some(button.id.clone());
            }
        });
    }
    pressed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(
        kind: &str,
        count: usize,
        sentence: &str,
        action: Option<(&str, bool)>,
    ) -> ReasonGroup {
        ReasonGroup {
            kind: kind.into(),
            count,
            sentence: sentence.into(),
            needs_nothing: false,
            action: action.map(|(label, enabled)| ReasonButton {
                label: label.into(),
                id: format!("do-{kind}"),
                enabled,
            }),
        }
    }

    #[test]
    fn groups_are_largest_first_and_empty_ones_are_dropped() {
        let groups = ordered(vec![
            group("b", 5, "five", None),
            group("none", 0, "nothing", None),
            group("a", 5, "also five", None),
            group("c", 90, "ninety", None),
        ]);
        let kinds: Vec<&str> = groups.iter().map(|g| g.kind.as_str()).collect();
        assert_eq!(kinds, ["c", "a", "b"]);
    }

    #[test]
    fn the_headline_replaces_a_bare_zero_with_the_reasons() {
        let mut fine = group("y", 371, "are already named", None);
        fine.needs_nothing = true;
        let groups = ordered(vec![
            group("x", 1129, "have no verified name", None),
            fine,
            group("z", 212, "already exist under the catalogue name", None),
        ]);
        assert_eq!(
            headline(0, 1714, &groups).as_deref(),
            Some(
                "0 of 1,714 can be done now. Already correctly named: 371. Need attention: 1,129 have no verified name, 212 already exist under the catalogue name."
            )
        );
    }

    #[test]
    fn nothing_held_back_says_nothing() {
        assert_eq!(headline(10, 10, &[]), None);
        assert_eq!(headline(0, 0, &[group("x", 3, "x", None)]), None);
    }

    #[test]
    fn drawing_the_groups_presses_nothing_by_itself() {
        let groups = vec![
            group("dups", 3, "already exist", Some(("See Duplicates", true))),
            group(
                "names",
                2,
                "have no verified name",
                Some(("Try another catalogue", false)),
            ),
        ];
        let context = egui::Context::default();
        let mut pressed = Some("unset".to_string());
        let output = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 400.0),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    pressed = show(ui, 0, 5, &groups);
                });
            },
        );
        assert_eq!(pressed, None);
        assert!(!output.shapes.is_empty(), "the groups were drawn");
    }
}
