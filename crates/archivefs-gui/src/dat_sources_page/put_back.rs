//! The way back after a saved change that stopped a catalogue being used as it
//! was: its system cleared or changed, its file replaced, or the catalogue
//! removed. Kept for this session. Pack updates have their own Undo.
use super::*;

/// What a list is used as: its system, file and name.
type Used = (Option<String>, PathBuf, String);

/// One catalogue as it was before the last such change.
#[derive(Debug, Clone)]
pub(super) struct PutBack {
    before: DatSourceEntry,
    /// How it was used right after the change; `None` when removed. The offer
    /// stands only while that is still so.
    after: Option<Used>,
}

fn state_of(registry: &DatSourceRegistry, id: &str) -> Option<Used> {
    registry.get(id).map(|entry| {
        (
            entry.platform.clone(),
            entry.path.clone(),
            entry.display_name.clone(),
        )
    })
}

fn is_no_intro_pack_list(entry: &DatSourceEntry) -> bool {
    archivefs_core::dat::older_entries::is_from_pack(entry.origin.as_deref())
}

/// What waits for the look at the files.
#[derive(Debug, Clone)]
pub(super) enum What {
    /// The removal with this name.
    Removal(String),
    /// What the last change on this page took away.
    LastChange,
}

/// Answers which entries still have the same file.
pub(super) type Looking = (What, Receiver<Vec<String>>);

/// Whether the file is there and still the one its last check saw. Asks the
/// storage, so never on the window's thread.
fn same_file(entry: &DatSourceEntry) -> bool {
    use archivefs_core::source_availability::StorageWatch;
    entry.health.observed_size_bytes.is_some()
        && StorageWatch::shared()
            .stat_waiting(&entry.path, true)
            .answered()
            .is_some_and(|file| {
                !entry
                    .health
                    .is_stale_now(entry.kind, file.size, file.modified)
            })
}

fn restore(registry: &mut DatSourceRegistry, before: &DatSourceEntry) -> Result<(), String> {
    let Some(entry) = registry.get_mut(&before.id) else {
        registry
            .put_back(before.clone())
            .map_err(|error| error.to_string())?;
        registry.forget_removed(before);
        return Ok(());
    };
    entry.display_name = before.display_name.clone();
    entry.platform = before.platform.clone();
    entry.platform_recognised_from = before.platform_recognised_from.clone();
    entry.recognition_receipt = before.recognition_receipt.clone();
    entry.platform_chosen_by_person = before.platform_chosen_by_person;
    entry.platform_from_suggestion = before.platform_from_suggestion;
    entry.automatic_system_declined = before.automatic_system_declined;
    if entry.path != before.path {
        entry.path = before.path.clone();
        entry.kind = before.kind;
        entry.health = before.health.clone();
        entry.enabled = before.enabled;
    }
    Ok(())
}

impl DatSourcesPageState {
    /// Looks on a worker which of `entries` have the same file as before, and
    /// then puts them back.
    pub(super) fn look_before_putting_back(&mut self, what: What, entries: Vec<DatSourceEntry>) {
        if entries.is_empty() {
            return self.finish_putting_back(what, &[]);
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-put-back".to_string())
            .spawn(move || {
                let same = entries.iter().filter(|entry| same_file(entry));
                let _ = sender.send(same.map(|entry| entry.id.clone()).collect());
            });
        match spawned {
            Ok(_) => {
                self.status_counts.said = Some("Putting them back\u{2026}".into());
                self.status_counts.putting_back = Some((what, receiver));
            }
            // Not looked at: their games are checked again.
            Err(_) => self.finish_putting_back(what, &[]),
        }
    }

    pub(super) fn poll_put_back(&mut self) {
        let Some((_, receiver)) = &self.status_counts.putting_back else {
            return;
        };
        let unchanged = match receiver.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Vec::new(),
            Ok(unchanged) => unchanged,
        };
        if let Some((what, _)) = self.status_counts.putting_back.take() {
            self.finish_putting_back(what, &unchanged);
        }
    }

    fn finish_putting_back(&mut self, what: What, unchanged: &[String]) {
        match what {
            What::Removal(batch) => self.finish_undo_removal(&batch, unchanged),
            What::LastChange => {
                self.status_counts.said = None;
                self.finish_put_back_catalogues(unchanged);
            }
        }
    }

    /// Notes what the save from `before` to the present list took away. A
    /// save that took nothing away leaves an earlier offer standing.
    ///
    /// A No-Intro pack import or rollback swaps the whole pack, and its ids
    /// come from positions in the pack, so one can name another system's list
    /// afterwards. Its lists are never put back one by one: the pack has its
    /// own rollback.
    pub(super) fn remember_way_back(&mut self, before: &DatSourceRegistry) {
        let pack_swapped = self.saved.entries().iter().any(|entry| {
            is_no_intro_pack_list(entry)
                && !before.entries().iter().any(|old| old.path == entry.path)
        });
        if pack_swapped {
            self.put_back
                .retain(|item| !is_no_intro_pack_list(&item.before));
        }
        let lost: Vec<PutBack> = before
            .entries()
            .iter()
            .filter(|entry| !(pack_swapped && is_no_intro_pack_list(entry)))
            // The status offers the Undo of these itself.
            .filter(|entry| !self.just_took_off(&entry.id))
            .filter_map(|entry| {
                let after = state_of(&self.saved, &entry.id);
                let kept = after.as_ref().is_some_and(|(platform, path, _)| {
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
                    (Some((_, path, _)), _) if *path != item.before.path => {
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
        if self.is_busy() {
            return;
        }
        let removed = self
            .standing_put_back()
            .filter(|item| item.after.is_none())
            .map(|item| item.before.clone())
            .collect();
        self.look_before_putting_back(What::LastChange, removed);
    }

    /// `unchanged`: a removed list with the same file keeps its results.
    fn finish_put_back_catalogues(&mut self, unchanged: &[String]) {
        let items: Vec<PutBack> = self.standing_put_back().cloned().collect();
        if items.is_empty() {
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
        self.taking_back = true;
        let put_back = self.save_registry(saved, unchanged);
        self.taking_back = false;
        if put_back {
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
