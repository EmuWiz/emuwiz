//! "Plays best with X. Why?": the one row that tells a person which emulator
//! suits this game for what they want to do, with plain-English choices.
//!
//! The data comes from `archivefs_core::emulator_recommendation` (APOLLO). Until
//! that lands, the `shape` module mirrors its agreed fields so the row can be
//! built and tested; swapping it for the core types is a one-line `use`.
//! The row never writes a preference: it only reports what was chosen.
#![allow(dead_code)]

use eframe::egui;

/// Mirror of the agreed `emulator_recommendation` shape (replaced by core).
pub(super) mod shape {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Choice {
        pub emulator: String,
        pub core: Option<String>,
        /// The Update Centre row key (the executable path).
        pub install_id: Option<String>,
        pub installed: bool,
        pub needs_update: bool,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Action {
        PlayWithPreferred,
        PlayWithRecommended,
        ExploreWith(Choice),
        Install(Choice),
        UpdateCore(Choice),
        FixCompatibility(String),
        Why,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Recommendation {
        pub preferred: Option<Choice>,
        pub recommended: Choice,
        pub differs: bool,
        pub why: String,
        pub technical: Vec<(String, String)>,
        pub actions: Vec<Action>,
        pub save_note: Option<String>,
    }
}
use shape::{Action, Choice, Recommendation};

/// What the person pressed. The page decides what to do with it; none of
/// these changes the global emulator preference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Pressed {
    PlayWithPreferred,
    PlayWithRecommended,
    ExploreWith(Choice),
    /// Open the Update Centre row for this install, to install it.
    Install(Choice),
    UpdateCore(Choice),
    FixCompatibility(String),
}

/// How an emulator is named to a person: "Mesen (core fceumm)" style.
pub(super) fn choice_name(choice: &Choice) -> String {
    match &choice.core {
        Some(core) => format!("{} ({core})", choice.emulator),
        None => choice.emulator.clone(),
    }
}

/// The headline sentence, in plain words.
pub(super) fn headline(rec: &Recommendation) -> String {
    let best = choice_name(&rec.recommended);
    if !rec.differs {
        return format!("Plays best with {best}.");
    }
    match &rec.preferred {
        Some(preferred) => format!(
            "Plays best with {best}. Your usual choice is {}.",
            choice_name(preferred)
        ),
        None => format!("Plays best with {best}."),
    }
}

/// Button label for one action; `None` for actions drawn another way.
pub(super) fn label(action: &Action, rec: &Recommendation) -> Option<String> {
    Some(match action {
        Action::PlayWithPreferred => match &rec.preferred {
            Some(p) => format!("Play using {}", choice_name(p)),
            None => "Play using my usual emulator".to_string(),
        },
        Action::PlayWithRecommended => format!("Play using {}", choice_name(&rec.recommended)),
        Action::ExploreWith(c) => format!("Explore using {}", choice_name(c)),
        Action::Install(c) => format!("Install {}", c.emulator),
        Action::UpdateCore(c) => format!("Update {}", choice_name(c)),
        Action::FixCompatibility(_) => "Fix compatibility".to_string(),
        Action::Why => return None,
    })
}

fn pressed(action: &Action) -> Option<Pressed> {
    Some(match action {
        Action::PlayWithPreferred => Pressed::PlayWithPreferred,
        Action::PlayWithRecommended => Pressed::PlayWithRecommended,
        Action::ExploreWith(c) => Pressed::ExploreWith(c.clone()),
        Action::Install(c) => Pressed::Install(c.clone()),
        Action::UpdateCore(c) => Pressed::UpdateCore(c.clone()),
        Action::FixCompatibility(r) => Pressed::FixCompatibility(r.clone()),
        Action::Why => return None,
    })
}

/// Draw the row. Returns what was pressed, if anything.
pub(super) fn show(ui: &mut egui::Ui, id: egui::Id, rec: &Recommendation) -> Option<Pressed> {
    let mut result = None;
    ui.group(|ui| {
        ui.label(egui::RichText::new(headline(rec)).strong());
        ui.horizontal_wrapped(|ui| {
            for action in &rec.actions {
                if let Some(text) = label(action, rec)
                    && ui.button(text).clicked()
                {
                    result = pressed(action);
                }
            }
            let open_id = id.with("why");
            let open = ui
                .ctx()
                .data(|d| d.get_temp::<bool>(open_id))
                .unwrap_or(false);
            if ui
                .selectable_label(open, "Why is this recommended?")
                .clicked()
            {
                ui.ctx().data_mut(|d| d.insert_temp(open_id, !open));
            }
        });
        let open = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(id.with("why")))
            .unwrap_or(false);
        if open {
            ui.label(&rec.why);
            if let Some(note) = &rec.save_note {
                ui.label(note);
            }
            if !rec.technical.is_empty() {
                ui.collapsing("Technical details", |ui| {
                    egui::Grid::new(id.with("tech")).show(ui, |ui| {
                        for (k, v) in &rec.technical {
                            ui.label(k);
                            ui.label(v);
                            ui.end_row();
                        }
                    });
                });
            }
        }
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(emulator: &str, core: Option<&str>) -> Choice {
        Choice {
            emulator: emulator.into(),
            core: core.map(str::to_string),
            install_id: Some(format!("/apps/{emulator}")),
            installed: true,
            needs_update: false,
        }
    }

    fn rec(differs: bool) -> Recommendation {
        let recommended = choice("Mesen", None);
        let preferred = choice("RetroArch", Some("fceumm"));
        Recommendation {
            preferred: Some(preferred),
            recommended: recommended.clone(),
            differs,
            why: "Its hidden features only reproduce on Mesen.".into(),
            technical: vec![("Core".into(), "mesen 0.9".into())],
            actions: vec![
                Action::PlayWithPreferred,
                Action::PlayWithRecommended,
                Action::ExploreWith(recommended),
                Action::Why,
            ],
            save_note: None,
        }
    }

    #[test]
    fn headline_names_the_best_and_the_usual_only_when_they_differ() {
        assert_eq!(headline(&rec(false)), "Plays best with Mesen.");
        assert_eq!(
            headline(&rec(true)),
            "Plays best with Mesen. Your usual choice is RetroArch (fceumm)."
        );
    }

    #[test]
    fn labels_are_plain_and_the_preferred_choice_is_always_offered() {
        let r = rec(true);
        let labels: Vec<String> = r.actions.iter().filter_map(|a| label(a, &r)).collect();
        assert_eq!(
            labels,
            [
                "Play using RetroArch (fceumm)",
                "Play using Mesen",
                "Explore using Mesen"
            ]
        );
        assert!(label(&Action::Why, &r).is_none());
    }

    #[test]
    fn install_and_update_carry_the_install_to_open_in_the_update_centre() {
        let r = rec(true);
        let missing = choice("Mesen", None);
        assert_eq!(
            label(&Action::Install(missing.clone()), &r).unwrap(),
            "Install Mesen"
        );
        assert_eq!(
            pressed(&Action::Install(missing.clone())),
            Some(Pressed::Install(missing))
        );
    }
}
