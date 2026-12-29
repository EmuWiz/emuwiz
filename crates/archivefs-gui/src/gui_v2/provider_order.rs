//! Which providers are asked and in what order, and what each may be sent.
//! Everything here is the engine's own saved policy; nothing is switched on by
//! itself.

use archivefs_core::metadata_engine::{
    default_engine_root,
    policy::{ProviderPolicy, load_policy},
    provider_registry::{descriptor, move_priority, set_consent},
};
use eframe::egui;
use std::path::PathBuf;

pub(super) struct State {
    root: Option<PathBuf>,
    policy: Option<ProviderPolicy>,
    note: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            root: default_engine_root().ok(),
            policy: None,
            note: None,
        }
    }
}

impl State {
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        crate::ui::components::card(ui, |ui| {
            egui::CollapsingHeader::new("Which providers are asked, and in what order")
                .default_open(false)
                .show(ui, |ui| self.contents(ui));
        });
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        let Some(root) = self.root.clone() else {
            ui.label("EmuWiz has no data folder.");
            return;
        };
        if self.policy.is_none() {
            match load_policy(&root) {
                Ok(policy) => self.policy = Some(policy),
                Err(why) => self.note = Some(why),
            }
        }
        ui.label(
            "Pictures already on this computer are used first. A provider that is sent \
             anything about your games is asked only when its box is ticked.",
        );
        let mut moved = None;
        let mut allowed = None;
        if let Some(policy) = &self.policy {
            for (place, provider) in policy.order.iter().copied().enumerate() {
                let Some(known) = descriptor(provider) else {
                    continue;
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("{}. {}", place + 1, provider.label()));
                    if place > 0 && ui.small_button("Ask earlier").clicked() {
                        moved = Some(provider);
                    }
                    let mut ticked = policy.has_consent(provider);
                    if ui
                        .checkbox(&mut ticked, format!("Allow. {}", known.sends.describe()))
                        .changed()
                    {
                        allowed = Some((provider, ticked));
                    }
                });
            }
        }
        if let Some(provider) = moved {
            self.note = move_priority(&root, provider, true).err();
            self.policy = None;
        }
        if let Some((provider, yes)) = allowed {
            self.note = set_consent(&root, provider, yes).err();
            self.policy = None;
        }
        if let Some(note) = &self.note {
            ui.add(egui::Label::new(note).wrap());
        }
    }
}
