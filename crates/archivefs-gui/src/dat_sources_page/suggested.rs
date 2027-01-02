//! Catalogues whose header names one system, but which are not ordinary game
//! lists: EmuWiz sets none of them by itself. The person can agree to all of
//! them at once, after seeing what they are, and take all back at once.
use super::*;
use archivefs_core::dat::catalogue_recognition::{CatalogueRecognition, same_platform};
use archivefs_core::dat::collection_counts::Buckets;
use archivefs_core::dat::workflow_status::{first_catalogues_line, why_asked};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// A pack that is being taken into use writes the same list.
pub(super) const BUSY: &str = "Wait for the running catalogue work to finish first.";

const FILE: &str = "suggested_systems.json";

/// One catalogue as the button set it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SetOne {
    id: String,
    system: String,
    /// Whether EmuWiz had been told not to set a system by itself.
    declined_before: bool,
    /// Which press of the button set it: 1, 2, ... A note written before this
    /// was kept has none (0): its catalogues cannot be told apart by occasion.
    #[serde(default)]
    batch: u32,
    /// When that press was made, in unix seconds; 0 if not known.
    #[serde(default)]
    at: u64,
}

impl SetOne {
    /// `entry`: this catalogue as it is now.
    fn still_so(&self, entry: Option<&DatSourceEntry>) -> bool {
        entry.is_some_and(|entry| {
            entry.platform_chosen_by_person && entry.platform.as_ref() == Some(&self.system)
        })
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    catalogues: Vec<SetOne>,
    /// Lists that were taken back and whose results are not marked for another
    /// check yet.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    still_to_mark: BTreeSet<String>,
    /// Lists that were saved and whose results are not carried over yet.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    still_to_carry: BTreeSet<String>,
    /// Of those: an earlier list was put back in their place (Undo), or none
    /// was in use there, so no result stands by what they were before.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    taken_back: BTreeSet<String>,
}

/// What was last set for all at once. Kept beside the catalogue list, so that
/// Undo is still there after a restart.
#[derive(Debug, Default)]
pub(super) struct Suggested {
    record: Record,
    /// The note is there and could not be read: it is never written over.
    unread: Option<String>,
    /// The lists in `still_to_mark` could not be noted: only this run of
    /// EmuWiz knows of them.
    not_noted: bool,
    /// `taken_back` has something that is not written down yet.
    to_note: bool,
    said: Option<Result<String, String>>,
    /// What the check of their games came to.
    outcome: Option<String>,
    /// The list and the count `outcome` was made of.
    outcome_of: Option<(u64, Option<PartsBySystem>)>,
}

/// The parts of each system in one count of the library.
type PartsBySystem = Arc<BTreeMap<String, Buckets>>;

/// What the page shows of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SuggestedView {
    /// How many the newest press set that can still be taken back.
    pub(crate) undo: usize,
    /// Every press whose catalogues can still be taken back, newest first.
    pub(crate) batches: Vec<UndoBatch>,
    pub(crate) outcome: Option<String>,
    pub(crate) said: Option<Result<String, String>>,
    /// The status at the top of the page says so and has Undo.
    pub(crate) said_above: bool,
}

/// The catalogues one press of the button set, as far as they are still so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UndoBatch {
    /// What to give [`DatSourcesPageAction::UndoSuggestedBatch`].
    pub(crate) batch: u32,
    pub(crate) count: usize,
    /// Unix seconds of the press; 0 for a note from before presses were told apart.
    pub(crate) at: u64,
}

impl Suggested {
    pub(super) fn load(config_path: &Path) -> Self {
        let text = match std::fs::read(config_path.with_file_name(FILE)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                return Self {
                    said: Some(Err(format!(
                        "EmuWiz could not read which systems were set in one step ({error}), so Undo for all of them is not offered now. Nothing was changed; EmuWiz reads it again at the next start."
                    ))),
                    unread: Some(error.to_string()),
                    ..Self::default()
                };
            }
        };
        match serde_json::from_slice(&text) {
            Ok(record) => Self {
                record,
                ..Self::default()
            },
            Err(_) => Self {
                said: Some(Err(damaged(config_path, &text))),
                ..Self::default()
            },
        }
    }

    /// Writes `record` in place of the note, unless that one could not be read.
    fn write(&self, config_path: &Path, record: &Record) -> Result<(), String> {
        match &self.unread {
            Some(error) => Err(format!(
                "the note about earlier ones cannot be read ({error})"
            )),
            None => write(config_path, record),
        }
    }

    /// What is said when results could not be marked.
    pub(super) fn not_marked(&self, error: &str) -> String {
        format!(
            "The catalogue list was saved, but the results found with these catalogues could not be marked for another check: {error}. Until then such games may still be shown as verified. {}",
            if self.not_noted || self.unread.is_some() {
                "EmuWiz could not note that for the next start either: check these games again yourself."
            } else {
                "EmuWiz tries it again at the next start."
            }
        )
    }

    pub(super) fn still_to_mark(&self) -> Vec<String> {
        self.record.still_to_mark.iter().cloned().collect()
    }

    /// Notes the lists before their results are marked. A note that cannot be
    /// written does not stop the work; it is lost only if EmuWiz ends first.
    pub(super) fn marking(&mut self, config_path: &Path, ids: &[String]) {
        let before = self.record.still_to_mark.len();
        self.record.still_to_mark.extend(ids.iter().cloned());
        if self.record.still_to_mark.len() != before {
            self.not_noted = self.write(config_path, &self.record).is_err();
        }
    }

    pub(super) fn still_to_carry(&self) -> Vec<String> {
        self.record.still_to_carry.iter().cloned().collect()
    }

    pub(super) fn taken_back(&self) -> BTreeSet<String> {
        self.record.taken_back.clone()
    }

    /// Of the lists just saved: those whose earlier results do not stand by
    /// what the list was before. Written down with [`Self::carrying`], and
    /// true until that is done.
    pub(super) fn takes_back(&mut self, ids: Vec<String>) {
        let before = self.record.taken_back.len();
        self.record.taken_back.extend(ids);
        self.to_note |= self.record.taken_back.len() != before;
    }

    /// As [`Self::marking`], for lists whose results are carried over first.
    pub(super) fn carrying(&mut self, config_path: &Path, ids: &[String]) {
        let before = self.record.still_to_carry.len();
        self.record.still_to_carry.extend(ids.iter().cloned());
        if self.record.still_to_carry.len() != before || std::mem::take(&mut self.to_note) {
            self.not_noted = self.write(config_path, &self.record).is_err();
        }
    }

    pub(super) fn marked(&mut self, config_path: &Path, done: impl Fn(&String) -> bool) {
        self.record.still_to_mark.retain(|id| !done(id));
        self.record.still_to_carry.retain(|id| !done(id));
        self.record.taken_back.retain(|id| !done(id));
        // Left behind it would only have those games checked once more.
        let _ = self.write(config_path, &self.record);
    }

    pub(super) fn answer(&self) -> Option<&Result<String, String>> {
        self.said.as_ref()
    }

    pub(super) fn forget_said(&mut self) {
        self.said = None;
    }
}

/// The note could not be understood: it is kept under another name, and a new
/// one takes its place, so this is said once.
fn damaged(config_path: &Path, text: &[u8]) -> String {
    use std::io::Write;
    let kept = (1..1000).find_map(|number| {
        let name = format!("suggested_systems.damaged-{number}.json");
        let mut file = std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(config_path.with_file_name(&name))
            .ok()?;
        file.write_all(text).ok()?;
        Some(name)
    });
    let kept = match kept {
        Some(name) => {
            let _ = write(config_path, &Record::default());
            format!(" The damaged note was kept as {name}.")
        }
        None => String::new(),
    };
    format!(
        "The systems that were set in one step can no longer be taken back in one step, because the note about them is damaged. The catalogues keep their systems, and each can be changed by itself. If some were taken back shortly before, some games may still be shown as verified; check them again.{kept}"
    )
}

/// Whole or not at all: an interrupted save leaves the earlier record.
fn write(config_path: &Path, record: &Record) -> Result<(), String> {
    use std::io::Write;
    let folder = config_path.parent().ok_or("no settings folder")?;
    let text = serde_json::to_vec_pretty(record).map_err(|error| error.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(|error| error.to_string())?;
    file.write_all(&text).map_err(|error| error.to_string())?;
    file.as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    file.persist(config_path.with_file_name(FILE))
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Some names in full, and how many more there are.
fn some(names: &[impl std::borrow::Borrow<str>]) -> String {
    const SHOWN: usize = 5;
    let shown = names[..names.len().min(SHOWN)].join(", ");
    match names.len().saturating_sub(SHOWN) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

fn catalogues(number: usize) -> String {
    match number {
        1 => "1 catalogue".into(),
        n => format!("{n} catalogues"),
    }
}

impl DatSourcesPageState {
    pub(super) fn suggested_view(&self) -> SuggestedView {
        let set = &self.suggested.record.catalogues;
        // Asked in every picture: most people have none.
        let mut batches: Vec<UndoBatch> = Vec::new();
        if !set.is_empty() {
            let saved = by_id(&self.saved);
            for one in set {
                if !one.still_so(saved.get(one.id.as_str()).copied()) {
                    continue;
                }
                match batches.iter_mut().find(|batch| batch.batch == one.batch) {
                    Some(batch) => batch.count += 1,
                    None => batches.push(UndoBatch {
                        batch: one.batch,
                        count: 1,
                        at: one.at,
                    }),
                }
            }
            batches.sort_by_key(|batch| std::cmp::Reverse(batch.batch));
        }
        let undo = batches.first().map_or(0, |batch| batch.count);
        SuggestedView {
            undo,
            batches,
            outcome: self.suggested.outcome.clone(),
            said: self.suggested.said.clone(),
            said_above: self.status_counts.named_systems_just_used
                && self.status_counts.said.is_some(),
        }
    }

    /// Every system of the count, for the table at the top of the page.
    pub(crate) fn note_system_tallies(
        &mut self,
        tallies: Option<&Arc<BTreeMap<String, crate::gui_v2::Tally>>>,
    ) {
        self.system_tallies = tallies.cloned();
    }

    /// Says what came of the systems that have no other catalogue. For one that
    /// had some before, nobody can tell which of them a game was read with.
    pub(crate) fn note_outcome_of_suggested(&mut self, by_system: Option<&PartsBySystem>) {
        // Asked in every picture, and there may be thousands of lists.
        let list = self.saved.revision();
        let same_count = |of: &Option<PartsBySystem>| match (of, by_system) {
            (Some(of), Some(now)) => Arc::ptr_eq(of, now),
            (of, now) => of.is_none() && now.is_none(),
        };
        let of = self.suggested.outcome_of.as_ref();
        if of.is_some_and(|(of, count)| *of == list && same_count(count)) {
            return;
        }
        let mut outcome = None;
        if let Some(by_system) = by_system
            && !self.suggested.record.catalogues.is_empty()
        {
            let saved = by_id(&self.saved);
            let set = self.suggested.record.catalogues.iter();
            let set: HashMap<&str, &str> = set
                .filter(|one| {
                    let entry = saved.get(one.id.as_str()).copied();
                    // Switched off since, it does nothing.
                    one.still_so(entry) && entry.is_some_and(|entry| entry.enabled)
                })
                .map(|one| (one.id.as_str(), one.system.as_str()))
                .collect();
            let mut systems: BTreeSet<&str> = set.values().copied().collect();
            let others: BTreeSet<&str> = self
                .saved
                .entries()
                .iter()
                .filter(|entry| entry.enabled && !set.contains_key(entry.id.as_str()))
                .filter_map(|entry| entry.platform.as_deref())
                .collect();
            systems.retain(|system| !others.iter().any(|other| same_platform(other, system)));
            let parts = systems.iter().filter_map(|system| by_system.get(*system));
            outcome = first_catalogues_line(parts);
        }
        self.suggested.outcome = outcome;
        self.suggested.outcome_of = Some((list, by_system.cloned()));
    }

    pub(crate) fn outcome_of_suggested(&self) -> Option<&str> {
        self.suggested.outcome.as_deref()
    }

    pub(super) fn use_suggested_systems(&mut self, choices: &[(String, String)]) {
        self.suggested.said = Some(self.try_use_suggested(choices, false));
    }

    /// The person pressed "use <system>" on a catalogue set to the wrong
    /// system: the system its header names replaces it, with the same Undo.
    pub(super) fn use_named_system_for_wrong(&mut self, id: &str, system: &str) {
        let choices = [(id.to_string(), system.to_string())];
        self.suggested.said = Some(self.try_use_suggested(&choices, true));
    }

    /// Takes back the newest press.
    pub(super) fn undo_suggested_systems(&mut self) {
        self.suggested.said = Some(self.try_undo_suggested(None));
        // What the status said of them is no longer so.
        if self.status_counts.named_systems_just_used {
            self.status_counts.named_systems_just_used = false;
            self.status_counts.said = None;
        }
    }

    /// Takes back one earlier press, named as the page shows it.
    pub(super) fn undo_suggested_batch(&mut self, batch: u32) {
        self.suggested.said = Some(self.try_undo_suggested(Some(batch)));
    }

    /// The answer, to be said where the button was pressed and not twice.
    pub(super) fn take_suggested_answer(&mut self) -> Option<String> {
        self.suggested.said.take().map(|said| match said {
            Ok(said) | Err(said) => said,
        })
    }

    /// Sets all of `choices` in one save, or none.
    fn try_use_suggested(
        &mut self,
        choices: &[(String, String)],
        replaces: bool,
    ) -> Result<String, String> {
        if self.load_error.is_some() {
            return Err("Not saved: the existing catalogue list could not be read.".into());
        }
        if self.is_busy() {
            return Err(BUSY.into());
        }
        if self.is_dirty() {
            return Err("Not saved: save or discard the other changes first.".into());
        }
        let mut next = self.saved.clone();
        // What was set before and is still so stays in the note, each as the
        // press that set it: this press is undone alone.
        let mut record = Record {
            catalogues: self
                .suggested
                .record
                .catalogues
                .iter()
                .filter(|one| one.still_so(self.saved.get(&one.id)))
                .cloned()
                .collect(),
            still_to_mark: self.suggested.record.still_to_mark.clone(),
            still_to_carry: self.suggested.record.still_to_carry.clone(),
            taken_back: self.suggested.record.taken_back.clone(),
        };
        let before = record.catalogues.len();
        let batch = record
            .catalogues
            .iter()
            .map(|one| one.batch)
            .max()
            .unwrap_or(0)
            + 1;
        let at = super::now_unix_seconds();
        let (mut left, mut removed) = (Vec::new(), 0_usize);
        for (id, system) in choices {
            // One that got a system meanwhile keeps it.
            if archivefs_core::canonical_platform_for_alias(system) == Some(system.as_str())
                && let Some(entry) = next.get_mut(id)
                && (entry.platform.is_none() || replaces)
            {
                record.catalogues.push(SetOne {
                    id: id.clone(),
                    system: system.clone(),
                    declined_before: entry.automatic_system_declined || replaces,
                    batch,
                    at,
                });
                entry.set_platform_by_person(Some(system.clone()));
                entry.platform_from_suggestion = true;
            } else if let Some(entry) = self.saved.get(id) {
                left.push(entry.display_name.clone());
            } else {
                removed += 1;
            }
        }
        let set = record.catalogues.len() - before;
        if set == 0 {
            return Err("Nothing was changed: these catalogues have a system by now.".into());
        }
        // The way back first. Alone it does nothing: it counts only for a
        // catalogue that is set as it says.
        let prepared = self.suggested.write(&self.config_path, &record);
        prepared.map_err(|error| {
            format!("Not saved, because Undo could not be prepared: {error}. Nothing was changed.")
        })?;
        if let Err(error) = self.save_checked(&next) {
            let _ = write(&self.config_path, &self.suggested.record);
            return Err(format!("{} Nothing was changed.", not_saved(&error)));
        }
        let mut said = format!(
            "Saved: {} now used for the system named in {}.",
            match set {
                1 => "1 catalogue is".into(),
                n => format!("{n} catalogues are"),
            },
            if set == 1 { "it" } else { "them" },
        );
        if !left.is_empty() {
            said.push_str(&format!(
                " Left as they are, because they have a system by now: {}.",
                some(&left)
            ));
        }
        said.push_str(&removed_meanwhile(removed));
        if before > 0 {
            said.push_str(&format!(
                " Undo takes back only these {set}; the {before} set before stay and can be undone separately.",
            ));
        }
        self.draft = next.clone();
        self.take_saved(next);
        self.suggested.record = record;
        self.suggested.outcome_of = None;
        Ok(said)
    }

    /// Takes back those that are still as [`Self::try_use_suggested`] left
    /// them, and names the others.
    fn try_undo_suggested(&mut self, batch: Option<u32>) -> Result<String, String> {
        // The newest press still in the note, unless one is asked for.
        let batch = batch.or_else(|| {
            let set = &self.suggested.record.catalogues;
            let now = |one: &&SetOne| one.still_so(self.saved.get(&one.id));
            set.iter().filter(now).map(|one| one.batch).max()
        });
        let (of_it, other): (Vec<_>, Vec<_>) = self
            .suggested
            .record
            .catalogues
            .iter()
            .cloned()
            .partition(|one| Some(one.batch) == batch);
        let (back, changed): (Vec<_>, Vec<_>) = of_it
            .into_iter()
            .partition(|one| one.still_so(self.saved.get(&one.id)));
        if back.is_empty() {
            return Err("There is nothing to undo.".into());
        }
        if self.is_busy() {
            return Err(BUSY.into());
        }
        let restore = |list: &mut DatSourceRegistry| {
            for one in back
                .iter()
                .filter(|one| one.still_so(list.get(&one.id)))
                .cloned()
                .collect::<Vec<_>>()
            {
                if let Some(entry) = list.get_mut(&one.id) {
                    entry.set_platform_by_person(None);
                    // Undo is no "no" to a system that proves itself later.
                    entry.automatic_system_declined = one.declined_before;
                }
            }
        };
        let mut next = self.saved.clone();
        restore(&mut next);
        let ids: Vec<String> = back.iter().map(|one| one.id.clone()).collect();
        // First that their results have to be marked: if EmuWiz ends right
        // after the save, the next start does it. Too much of it only has
        // some games checked once more.
        let mut record = Record {
            catalogues: self.suggested.record.catalogues.clone(),
            still_to_mark: self.suggested.record.still_to_mark.clone(),
            still_to_carry: self.suggested.record.still_to_carry.clone(),
            taken_back: self.suggested.record.taken_back.clone(),
        };
        if self.database_path.is_some() {
            record.still_to_mark.extend(ids.iter().cloned());
        }
        let noted = self.suggested.write(&self.config_path, &record);
        noted.map_err(|error| {
            format!("Not saved, because it could not be noted: {error}. Nothing was changed.")
        })?;
        if let Err(error) = self.save_checked(&next) {
            let _ = write(&self.config_path, &self.suggested.record);
            return Err(format!("{} Nothing was changed.", not_saved(&error)));
        }
        self.take_saved(next);
        // Other changes that wait for Save stay.
        restore(&mut self.draft);
        // The other presses stay, each undoable by itself.
        record.catalogues = other;
        self.suggested.record = record;
        self.suggested.outcome_of = None;
        // Left behind it would do nothing: none of them is set as it says.
        let _ = write(&self.config_path, &self.suggested.record);
        self.mark_results_stale_in_background(ids);
        let mut said = format!(
            "Saved: {} without a system again. Games that were verified with {} are checked again if another catalogue for their system is in use.",
            match back.len() {
                1 => "1 catalogue is".into(),
                n => format!("{n} catalogues are"),
            },
            if back.len() == 1 { "it" } else { "them" },
        );
        let left: Vec<&str> = changed
            .iter()
            .filter_map(|one| self.saved.get(&one.id))
            .map(|entry| entry.display_name.as_str())
            .collect();
        if !left.is_empty() {
            said.push_str(&format!(
                " Changed since and left as they are: {}.",
                some(&left)
            ));
        }
        said.push_str(&removed_meanwhile(changed.len() - left.len()));
        Ok(said)
    }
}

fn removed_meanwhile(number: usize) -> String {
    match number {
        0 => String::new(),
        1 => " 1 catalogue is no longer in your list.".into(),
        n => format!(" {n} catalogues are no longer in your list."),
    }
}

/// What a list is, in a person's words, and what using it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    AddOns,
    Development,
    MemoryCards,
    OlderDumps,
    Downloads,
    Encryption,
    OutsideRedump,
    Other,
}

impl Kind {
    fn of(header: &CatalogueRecognition) -> Self {
        let CatalogueRecognition::Extras { what, .. } = header else {
            return Self::OutsideRedump;
        };
        let says = |words: &[&str]| words.iter().any(|word| what.contains(word));
        if says(&["Update", "DLC", "Content", "Avatars", "Themes"]) {
            Self::AddOns
        } else if says(&["Development", "Dev ROMs", "Lotcheck", "NPDP"]) {
            Self::Development
        } else if says(&["Memory Card", "Visual Memory"]) {
            Self::MemoryCards
        } else if says(&["Deprecated"]) {
            Self::OlderDumps
        } else if says(&["Digital", "CDN", "PSN"]) {
            Self::Downloads
        } else if says(&["crypted"]) {
            Self::Encryption
        } else {
            Self::Other
        }
    }

    fn says(self) -> &'static str {
        match self {
            Self::AddOns => {
                "Updates, DLC and other add-ons. They can verify such files, not the games themselves."
            }
            Self::Development => {
                "Development material. They can verify files from development kits and test copies."
            }
            Self::MemoryCards => "Memory card contents. They can verify such files.",
            Self::OlderDumps => {
                "Older dumps. They can verify copies that the newer lists no longer name."
            }
            Self::Downloads => "Games sold as downloads. They can verify such copies.",
            Self::Encryption => {
                "Games as encrypted or decrypted copies. A file is only ever one of the two, so these lists do not get in each other's way."
            }
            Self::OutsideRedump => {
                "Discs collected outside Redump, whose list vouches for its discs. They can verify discs that Redump does not know."
            }
            Self::Other => "Other special lists. They can verify exactly the files that they name.",
        }
    }
}

pub(super) fn covers(header: &CatalogueRecognition) -> Option<Covers> {
    matches!(
        header,
        CatalogueRecognition::Extras { .. } | CatalogueRecognition::NeedsReview { .. }
    )
    .then(|| Covers(Kind::of(header)))
}

/// What part of a system's games a list covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Covers(Kind);

/// The way back for each press of the button. Always there while it does
/// something, not only while catalogues without a system are shown.
pub(super) fn show_undo(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
) -> Option<DatSourcesPageAction> {
    if let Some(Ok(said)) = &view.suggested.said {
        ui.label(said);
    }
    let mut action = None;
    for (index, batch) in view.suggested.batches.iter().enumerate() {
        let (said, button) = undo_words(batch);
        let pressed = ui
            .horizontal_wrapped(|ui| {
                ui.label(said);
                ui.button(button).clicked()
            })
            .inner;
        if pressed && action.is_none() {
            action = Some(if index == 0 {
                DatSourcesPageAction::UndoSuggestedSystems
            } else {
                DatSourcesPageAction::UndoSuggestedBatch(batch.batch)
            });
        }
    }
    if view.suggested.undo > 0
        && let Some(outcome) = &view.suggested.outcome
    {
        ui.label(outcome);
    }
    // Below the button, which stays where it was pressed.
    if let Some(Err(error)) = &view.suggested.said {
        ui.colored_label(widgets::StatusTone::Warning.color(ui), error);
    }
    action
}

/// "13:22", in the person's own timezone; UTC, labelled, if the system cannot say.
pub(crate) fn clock_time(unix: u64) -> String {
    let clock = unix as libc::time_t;
    // SAFETY: `localtime_r` writes only into the `tm` it is given.
    let local = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&clock, &mut tm).is_null()).then_some(tm)
    };
    match local {
        Some(tm) => format!("{:02}:{:02}", tm.tm_hour, tm.tm_min),
        None => format!("{:02}:{:02} UTC", unix % 86_400 / 3600, unix % 3600 / 60),
    }
}

/// What the page says of one press, and its button.
pub(crate) fn undo_words(batch: &UndoBatch) -> (String, String) {
    let many = catalogues(batch.count);
    if batch.at == 0 {
        // Written before presses were told apart: nothing says which was which.
        (
            format!(
                "The system of {many} was set in one step, on one or several occasions; they can only be undone together."
            ),
            format!("Undo all {}", batch.count),
        )
    } else {
        let time = clock_time(batch.at);
        (
            format!("The system of {many} was set in one step at {time}."),
            format!("Undo the {} assignments made at {time}", batch.count),
        )
    }
}

/// The catalogues that have exactly one suggestion, by that system.
fn by_system<'a>(
    view: &'a DatSourcesPageView,
    ui_state: &'a DatSourcesPageUi,
) -> BTreeMap<&'a str, Vec<&'a DatSourceRowView>> {
    let mut systems: BTreeMap<&str, Vec<&DatSourceRowView>> = BTreeMap::new();
    let Some(asked) = &ui_state.needs_system else {
        return systems;
    };
    for row in &view.rows {
        if ui_state.needs_a_system(row)
            && let Some([one]) = asked.get(&row.id).map(Vec::as_slice)
        {
            systems.entry(one).or_default().push(row);
        }
    }
    systems
}

/// Those that one button sets together. They are not listed one by one until
/// the person asks for it; what only the person can decide always is.
pub(super) fn folded(view: &DatSourcesPageView, ui_state: &DatSourcesPageUi) -> BTreeSet<String> {
    let asks = ui_state.local_source_status == LocalDatStatusFilter::NeedsSystem
        && !ui_state.one_by_one
        && ui_state.local_source_query.trim().is_empty();
    if !asks {
        return BTreeSet::new();
    }
    let together: BTreeSet<_> = by_system(view, ui_state)
        .into_values()
        .flatten()
        .map(|row| row.id.clone())
        .collect();
    // One alone has its own button in its row.
    if together.len() < 2 {
        return BTreeSet::new();
    }
    together
}

/// The button for all that have exactly one suggestion, and what it does.
pub(super) fn show(
    ui: &mut egui::Ui,
    view: &DatSourcesPageView,
    ui_state: &mut DatSourcesPageUi,
) -> Option<DatSourcesPageAction> {
    let asked = ui_state.needs_system.as_ref()?;
    let open: Vec<&DatSourceRowView> = view
        .rows
        .iter()
        .filter(|row| ui_state.needs_a_system(row))
        .collect();
    if open.is_empty() {
        return None;
    }
    let several = open
        .iter()
        .any(|row| asked.get(&row.id).is_some_and(|systems| systems.len() > 1));
    // Folded, the list is short and the status just above it says why.
    if folded(view, ui_state).is_empty() {
        ui.label(why_asked(open.len(), several));
    }
    let systems = by_system(view, ui_state);
    let number: usize = systems.values().map(Vec::len).sum();
    if number < 2 {
        return None;
    }
    let (mut set, mut turn) = (false, false);
    ui.horizontal_wrapped(|ui| {
        set = widgets::action_button(
            ui,
            format!("Set the system for all {number}"),
            widgets::ActionStyle::Primary,
            !view.dirty,
        )
        .on_disabled_hover_text("Save or discard the other changes first.")
        .clicked();
        turn = ui
            .button(if ui_state.one_by_one {
                "Fold them up"
            } else {
                "Choose one by one"
            })
            .clicked();
    });
    ui.label("No game is moved, renamed or changed. You can undo it for all of them, also after a restart.");
    egui::CollapsingHeader::new("What this does, system by system")
        .id_salt("suggested-systems")
        .show(ui, |ui| {
            ui.label("A game that is missing from one of these lists is not marked as wrong.");
            for (system, rows) in &systems {
                let name = archivefs_core::platform::display_name_for(system);
                egui::CollapsingHeader::new(format!("{name}: {}", rows.len()))
                    .id_salt(("suggested-systems", *system))
                    .default_open(systems.len() < 4)
                    .show(ui, |ui| {
                        let mut kinds: BTreeMap<Kind, Vec<&&DatSourceRowView>> = BTreeMap::new();
                        for row in rows {
                            let kind = row.covers.map_or(Kind::Other, |covers| covers.0);
                            kinds.entry(kind).or_default().push(row);
                        }
                        for (kind, rows) in kinds {
                            ui.label(kind.says());
                            for row in rows {
                                ui.weak(format!("  \u{2022} {}", row.name_told_apart()));
                            }
                        }
                    });
            }
        });
    let action = set.then(|| {
        let all = systems.iter().flat_map(|(system, rows)| {
            rows.iter()
                .map(|row| (row.id.clone(), (*system).to_string()))
        });
        DatSourcesPageAction::UseSuggestedSystems(all.collect())
    });
    if turn {
        ui_state.one_by_one = !ui_state.one_by_one;
    }
    if set {
        ui_state.system_chosen_for = None;
    }
    action
}
