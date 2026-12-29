//! Which provider is asked first: the engine's saved order, moved with a button.

use archivefs_core::metadata_aggregation::Provider;
use archivefs_core::metadata_engine::{
    default_engine_root,
    policy::{ProviderPolicy, load_policy, save_policy},
};
use eframe::egui;
use std::path::PathBuf;

/// Moves the provider one place earlier.
fn earlier(policy: &mut ProviderPolicy, provider: Provider) {
    if let Some(at) = policy.order.iter().position(|one| *one == provider)
        && at > 0
    {
        policy.order.swap(at, at - 1);
    }
}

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
            egui::CollapsingHeader::new("Which provider is asked first")
                .default_open(false)
                .show(ui, |ui| {
                    let Some(root) = &self.root else {
                        ui.label("EmuWiz has no data folder.");
                        return;
                    };
                    if self.policy.is_none() {
                        match load_policy(root) {
                            Ok(policy) => self.policy = Some(policy),
                            Err(why) => self.note = Some(why),
                        }
                    }
                    ui.label(
                        "Pictures already on this computer are used first. Only what is still \
                         missing is asked for, in this order.",
                    );
                    let Some(policy) = &mut self.policy else {
                        if let Some(note) = &self.note {
                            ui.add(egui::Label::new(note).wrap());
                        }
                        return;
                    };
                    let mut moved = None;
                    for (place, provider) in policy.order.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("{}. {}", place + 1, provider.label()));
                            if place > 0 && ui.small_button("Ask earlier").clicked() {
                                moved = Some(*provider);
                            }
                        });
                    }
                    if let Some(provider) = moved {
                        earlier(policy, provider);
                        self.note = save_policy(root, policy).err();
                    }
                    if let Some(note) = &self.note {
                        ui.add(egui::Label::new(note).wrap());
                    }
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_moves_one_place_and_the_first_stays() {
        let mut policy = ProviderPolicy::default();
        let (first, second) = (policy.order[0], policy.order[1]);
        earlier(&mut policy, second);
        assert_eq!(&policy.order[..2], &[second, first]);
        earlier(&mut policy, second);
        assert_eq!(policy.order[0], second);
    }
}
