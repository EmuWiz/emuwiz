//! The way back after a saved change that stopped a catalogue being used as it
//! was: its system cleared or changed, its file replaced, or the catalogue
//! removed. Kept for this session. Pack updates have their own Undo.
use super::*;

/// One catalogue as it was before the last such change.
#[derive(Debug, Clone)]
pub(super) struct PutBack {
    before: DatSourceEntry,
    /// Its system and file right after the change; `None` when removed. The
    /// offer stands only while that is still so.
    after: Option<(Option<String>, PathBuf)>,
}

fn state_of(registry: &DatSourceRegistry, id: &str) -> Option<(Option<String>, PathBuf)> {
    registry
        .get(id)
        .map(|entry| (entry.platform.clone(), entry.path.clone()))
}

fn restore(registry: &mut DatSourceRegistry, before: &DatSourceEntry) -> Result<(), String> {
    let Some(entry) = registry.get_mut(&before.id) else {
        return registry
            .add(before.clone())
            .map_err(|error| error.to_string());
    };
    entry.platform = before.platform.clone();
    entry.platform_recognised_from = before.platform_recognised_from.clone();
    entry.recognition_receipt = before.recognition_receipt.clone();
    entry.platform_chosen_by_person = before.platform_chosen_by_person;
    entry.automatic_system_declined = before.automatic_system_declined;
    if entry.path != before.path {
        entry.path = before.path.clone();
        entry.kind = before.kind;
        entry.health = before.health.clone();
    }
    Ok(())
}

impl DatSourcesPageState {
    /// Notes what the save from `before` to the present list took away. A
    /// save that took nothing away leaves an earlier offer standing.
    pub(super) fn remember_way_back(&mut self, before: &DatSourceRegistry) {
        let lost: Vec<PutBack> = before
            .entries()
            .iter()
            .filter_map(|entry| {
                let after = state_of(&self.saved, &entry.id);
                let kept = after.as_ref().is_some_and(|(platform, path)| {
                    *path == entry.path && (entry.platform.is_none() || *platform == entry.platform)
                });
                (!kept).then(|| PutBack {
                    before: entry.clone(),
                    after,
                })
            })
            .collect();
        if !lost.is_empty() {
            self.put_back = lost;
        }
    }

    fn standing_put_back(&self) -> impl Iterator<Item = &PutBack> {
        self.put_back
            .iter()
            .filter(|item| state_of(&self.saved, &item.before.id) == item.after)
    }

    /// What can be put back, one plain line for each catalogue.
    pub(super) fn put_back_lines(&self) -> Vec<String> {
        self.standing_put_back()
            .map(|item| {
                let name = &item.before.display_name;
                match (&item.after, item.before.platform_display()) {
                    (None, _) => format!("\u{201c}{name}\u{201d} was removed."),
                    (Some((_, path)), _) if *path != item.before.path => {
                        format!("\u{201c}{name}\u{201d} now uses another file.")
                    }
                    (Some(_), Some(system)) => {
                        format!("\u{201c}{name}\u{201d} is no longer used for {system}.")
                    }
                    (Some(_), None) => format!("\u{201c}{name}\u{201d} was changed."),
                }
            })
            .collect()
    }

    /// Puts those catalogues back as they were and saves that alone: other
    /// unsaved edits on the page stay unsaved.
    pub(super) fn put_back_catalogues(&mut self) {
        let items: Vec<PutBack> = self.standing_put_back().cloned().collect();
        if items.is_empty() || self.is_busy() {
            return;
        }
        let mut saved = self.saved.clone();
        let mut draft = self.draft.clone();
        for item in &items {
            if let Err(error) =
                restore(&mut saved, &item.before).and_then(|()| restore(&mut draft, &item.before))
            {
                self.action_error = Some(format!("Nothing was put back: {error}"));
                return;
            }
        }
        self.action_error = None;
        self.put_back.clear();
        if self.save_registry(saved) {
            for item in &items {
                self.validations.remove(&item.before.id);
                self.diagnostic_groups.remove(&item.before.id);
                self.coverage_cache.remove(&item.before.id);
            }
            self.draft = draft;
        } else {
            self.put_back = items;
        }
    }
}

pub(super) fn show_put_back(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    if view.put_back.is_empty() {
        return None;
    }
    ui.add_space(6.0);
    for line in view.put_back.iter().take(3) {
        ui.label(line);
    }
    if view.put_back.len() > 3 {
        ui.label(format!("And {} more.", view.put_back.len() - 3));
    }
    widgets::action_button(
        ui,
        if view.put_back.len() == 1 {
            "Put it back"
        } else {
            "Put them back"
        },
        widgets::ActionStyle::Secondary,
        !view.background_busy,
    )
    .clicked()
    .then_some(DatSourcesPageAction::PutBackCatalogues)
}
