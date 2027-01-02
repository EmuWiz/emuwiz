//! A folder or a ZIP of catalogues in one press: every list in it is read,
//! compared with the ones in use, given its system and used, and the page says
//! what became of each. No-Intro's lists go on to the No-Intro pack import.
use super::add_any::PackVerdict;
use super::*;
use crate::ui::layout::NestedScroll;
use archivefs_core::dat::catalogue_import::{
    self, ImportReport, ListsRead, Use, how_used, read_lists, why_not_supported,
};
use archivefs_core::identity_source::no_intro::OLDER_ENTRIES;

/// What the last import brought, for the page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ListsImport {
    /// The folder or ZIP, without where it is.
    pub(crate) from: String,
    pub(crate) report: ImportReport,
    /// No-Intro lists that are still being read, or wait for an answer.
    pub(crate) no_intro_open: usize,
    /// The entries of the lists, but for No-Intro's.
    pub(super) ids: BTreeSet<String>,
    /// No-Intro's lists were among them, and are entries now.
    pub(super) no_intro: bool,
    /// Which of them identification asks; `None` until that is known.
    pub(crate) used: Option<Use>,
}

impl DatSourcesPageState {
    /// A folder of lists that was added as one entry (as builds before
    /// dev.10.8-r17 did) is of no use like that: its lists are taken in by
    /// themselves, once. The folder's entry is switched off then, and the
    /// files stay where they are.
    pub(super) fn take_in_a_folder(&mut self) {
        if self.is_busy()
            || self.is_dirty()
            || self.pack_detect.is_some()
            || self.pack_reconcile.is_some()
            || self.catalogue_check.is_some()
            || self.no_intro_check.is_some()
            || self.no_intro_one_press
        {
            return;
        }
        if self.no_intro_question.is_none() {
            for path in std::mem::take(&mut self.update_all.folders_waiting) {
                self.update_all.folders_looked_at.remove(&path);
            }
        }
        let looked_at = &self.update_all.folders_looked_at;
        let found = self.update_all.found_pack.as_ref().map(|(path, _)| path);
        let Some(path) = self
            .saved
            .entries()
            .iter()
            .filter(|entry| entry.kind == DatSourceKind::Folder && entry.enabled)
            .filter(|entry| entry.health.state() == DatHealthState::NotChecked)
            .map(|entry| &entry.path)
            .chain(found)
            .find(|path| !looked_at.contains(*path))
            .cloned()
        else {
            return;
        };
        if !self.adds_by_itself() {
            return;
        }
        self.update_all.folders_looked_at.insert(path.clone());
        self.update_all.taking_in = Some(path.clone());
        self.add_catalogues(path);
    }

    pub(super) fn import_lists(&mut self, path: PathBuf, by_itself: bool) {
        // The import saves the list, and with it what nobody has decided yet.
        if self.is_dirty() {
            self.action_error = Some("Save or discard your changes to the list first.".to_string());
            return;
        }
        if !by_itself {
            self.update_all.lists_import.clear();
            self.update_all.import_use = None;
            self.no_intro_question = None;
        }
        self.update_all.pack_notice = None;
        let registry = self.saved.clone();
        let root = self.managed_root.join(catalogue_import::STORE_FOLDER);
        let database_path = self.database_path.clone();
        self.start_tosec_worker(
            "Reading the catalogues you chose. The window stays usable.",
            move || {
                let owned = update_all::owned_platforms(database_path.as_deref());
                let read = Box::new(read_lists(&path, &root, &registry, &owned));
                tosec_job::TosecJobResult::ListsRead { path, read }
            },
        );
    }

    pub(super) fn lists_read(&mut self, path: PathBuf, read: Result<ListsRead, String>) {
        let from = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let found = self.update_all.found_pack.as_ref();
        let by_itself = found.is_some_and(|(found, _)| *found == path);
        let mut read = match read {
            Ok(read) => read,
            Err(why) => {
                if by_itself {
                    self.leave_found_pack();
                }
                self.action_error = Some(format!("Nothing was added from {from}: {why}."));
                return;
            }
        };
        if by_itself {
            if read.no_intro == 0 {
                self.leave_found_pack();
                self.update_all.pack_notice = Some(format!(
                    "{from} in Downloads has no No-Intro catalogues, so nothing was added from it. Add it yourself to use what is in it."
                ));
                return;
            }
            // Only what is No-Intro's own is added without a click.
            read.report = ImportReport {
                invalid: read.report.invalid,
                ..Default::default()
            };
            read.there.clear();
            for list in read.lists.drain(..) {
                let why = "it is not one of No-Intro's. Add the file yourself to use it";
                read.report.kept.push((list.name, why.to_string()));
            }
        }
        // One question at a time: this folder's turn comes after the answer.
        if read.no_intro > 0
            && let Some(question) = self.no_intro_question.as_mut()
        {
            let waits = format!(
                "{from} has No-Intro catalogues too. It waits for your answer here, and is added after it."
            );
            if !question.contains(&waits) {
                question.insert_str(0, &format!("{waits}\n"));
            }
            self.update_all.folders_waiting.push(path);
            return;
        }
        if read.report == ImportReport::default() && read.no_intro == 0 {
            self.action_error = Some(format!("There is no catalogue in {from}."));
            return;
        }
        // With No-Intro lists it is done only when those are settled too.
        let whole_folder = read.no_intro == 0
            && catalogue_import::folder_taken_in(&mut self.saved.clone(), &path) > 0;
        let mut ids: BTreeSet<String> = read.there.iter().cloned().collect();
        if !read.lists.is_empty() || whole_folder {
            match self.enter_lists(&path, &read) {
                Ok(entered) => ids.extend(entered),
                Err(why) => {
                    self.action_error = Some(format!("Nothing was added from {from}: {why}"));
                    return;
                }
            }
        }
        self.update_all.lists_import.push(Arc::new(ListsImport {
            from,
            report: read.report,
            no_intro_open: read.no_intro,
            ids,
            no_intro: false,
            used: None,
        }));
        if read.no_intro > 0 {
            self.update_all.pack_offered = self
                .no_intro_selected_pack
                .take()
                .filter(|offered| *offered != path);
            self.update_all.pack_folder = Some(path.clone());
            self.apply(DatSourcesPageAction::ChooseNoIntroPack { path });
            self.use_chosen_no_intro_pack();
            if self.tosec_job.is_some() {
                // The lists are checked together, once that is done.
                return;
            }
        }
        self.check_imported_lists();
    }

    fn enter_lists(&mut self, path: &Path, read: &ListsRead) -> Result<Vec<String>, String> {
        if self.is_dirty() {
            return Err("the list was changed meanwhile. Save it and add them again.".into());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let mut next = self.saved.clone();
        let entered = catalogue_import::enter(
            &mut next,
            &read.lists,
            &now.as_nanos().to_string(),
            now.as_secs(),
            path,
        )?;
        if read.no_intro == 0 {
            catalogue_import::folder_taken_in(&mut next, path);
        }
        if !self.save_registry(next.clone(), &[]) {
            let why = match &self.save_state {
                DatSaveState::Failed(why) => why.clone(),
                _ => "the list could not be saved.".into(),
            };
            return Err(why);
        }
        for id in read.lists.iter().filter_map(|list| list.replaces.as_ref()) {
            self.validations.remove(id);
            self.diagnostic_groups.remove(id);
            self.coverage_cache.remove(id);
        }
        self.draft = next;
        self.update_all.import_changed |= !read.lists.is_empty();
        self.remember_left_off_pack_catalogues(&entered.left_off);
        Ok(entered.ids)
    }

    /// Once the lists are checked and have their systems, counts which of them
    /// identification asks. Until then the page does not say they are used.
    pub(super) fn poll_import_use(&mut self) -> bool {
        if let Some(receiver) = self.update_all.import_use.as_ref() {
            let found = match receiver.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                found => found.ok(),
            };
            self.update_all.import_use = None;
            let counted = self
                .update_all
                .lists_import
                .iter_mut()
                .find(|import| import.used.is_none());
            if let (Some(import), Some(found)) = (counted, found) {
                let import = Arc::make_mut(import);
                import.used = Some(found);
                self.update_all.activity_notes.push(sentence(import));
            }
            // The lists are saved and checked by now: "Your systems" shows
            // the ones from before until it is read again.
            self.refresh_catalogue_coverage();
            return true;
        }
        let Some(import) = self
            .update_all
            .lists_import
            .iter()
            .find(|import| import.used.is_none())
        else {
            return false;
        };
        if self.is_busy()
            || self.is_dirty()
            || self.no_intro_one_press
            || self.pack_reconcile.is_some()
            || self.pack_detect.is_some()
            || self.pack_reconcile_seen != self.identity_enrichment_generation
        {
            return false;
        }
        let mut ids = import.ids.clone();
        if import.no_intro {
            ids.extend(
                self.saved
                    .entries()
                    .iter()
                    .filter(|entry| {
                        let origin = entry.origin.as_deref().unwrap_or_default();
                        origin.contains("No-Intro pack import")
                    })
                    .map(|entry| entry.id.clone()),
            );
        }
        let registry = self.saved.clone();
        let managed_sources = self.managed_sources.clone();
        let managed_root = self.managed_root.clone();
        let limits = self.limits;
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let inputs = archivefs_core::dat::catalogue_selection::CatalogueInventoryInputs {
                local_registry: &registry,
                managed_sources: &managed_sources,
                managed_root: &managed_root,
                limits,
            };
            let _ = sender.send(how_used(inputs, &ids));
        });
        self.update_all.import_use = Some(receiver);
        false
    }

    /// Checks the lists that were added, and saves that, so that the systems
    /// that are certain are set.
    pub(super) fn check_imported_lists(&mut self) {
        let clean = !self.is_dirty();
        let signalled = self.identity_enrichment_generation;
        self.start_validate_matching(true);
        self.pack_checks_autosave = clean && self.job.is_some();
        let changed = std::mem::take(&mut self.update_all.import_changed);
        if changed && self.job.is_none() {
            // Nothing is left to check: the games are looked at again now,
            // once for the whole import.
            self.signal_identification_since(signalled);
        }
    }

    /// The No-Intro lists of a folder or ZIP are in use, or the person said no:
    /// it is not taken in again at the next start. Without `save` the caller
    /// saves the list.
    pub(super) fn settle_pack_folder(&mut self, save: bool) {
        self.remember_found_pack();
        let Some(path) = self.update_all.pack_folder.take() else {
            return;
        };
        let clean = !self.is_dirty();
        if catalogue_import::folder_taken_in(&mut self.draft, &path) > 0 && clean && save {
            self.save_registry(self.draft.clone(), &[]);
        }
    }

    /// A file in Downloads that is no use, or not ours to add without a click,
    /// is not looked at again until it changes.
    fn leave_found_pack(&mut self) {
        if let Some((_, key)) = self.update_all.found_pack.take() {
            self.remember_downloads(vec![key]);
        }
    }

    /// Notes a pack found in Downloads as dealt with, when it was this one.
    pub(super) fn remember_found_pack(&mut self) {
        let found = self.update_all.found_pack.clone();
        if let Some((path, key)) = found
            && self.update_all.pack_folder.as_ref() == Some(&path)
        {
            self.update_all.found_pack = None;
            self.remember_downloads(vec![key]);
        }
    }

    /// Adds the No-Intro lists to what the import says, once it is settled what
    /// becomes of them.
    pub(super) fn report_no_intro_lists(&mut self, verdict: &PackVerdict) {
        // Another folder may have been taken in while the question was open.
        let Some(import) = self
            .update_all
            .lists_import
            .iter_mut()
            .rfind(|import| import.no_intro_open > 0)
        else {
            return;
        };
        let import = Arc::make_mut(import);
        let Some(staged) = self.no_intro_staged.as_ref() else {
            return;
        };
        let report = &mut import.report;
        for one in &staged.rejected {
            let list = (one.member.clone(), one.reason.clone());
            if one.damaged {
                report.invalid.push(list);
            } else if one.yours_stays {
                report.kept.push(list);
            } else {
                continue;
            }
            import.no_intro_open = import.no_intro_open.saturating_sub(1);
        }
        let mine = self
            .no_intro_installed
            .as_ref()
            .map_or(&[][..], |mine| mine.accepted.as_slice());
        let left = std::mem::take(&mut import.no_intro_open);
        import.no_intro = true;
        import.used = None;
        self.update_all.import_use = None;
        for list in &staged.accepted {
            if list.member.starts_with(OLDER_ENTRIES) {
                let why = format!(
                    "{}, kept for {} entries the newer list no longer has",
                    list.upstream_version.as_deref().unwrap_or("no date"),
                    list.entry_count
                );
                report.older.push((list.system_name.clone(), why));
            }
        }
        // The lists of yours that are not in the pack stay, and were not in
        // what was chosen; they come last.
        for list in staged.accepted.iter().take(left) {
            let name = list.system_name.clone();
            let same =
                |one: &&archivefs_core::identity_source::no_intro::NoIntroPackMemberInspection| {
                    one.system_name == list.system_name && one.variant == list.variant
                };
            if let Some(why) = why_not_supported(&name, None) {
                report.not_supported.push((name, why));
            } else if mine
                .iter()
                .any(|one| one.artifact_sha256 == list.artifact_sha256)
                || matches!(verdict, PackVerdict::Leave(_))
            {
                report.unchanged.push(name);
            } else if mine.iter().any(|one| same(&one)) {
                report.updated.push(name);
            } else {
                report.imported.push(name);
            }
        }
    }
}

/// What became of the lists, in one sentence.
pub(super) fn sentence(import: &ListsImport) -> String {
    let report = &import.report;
    let counts = [
        (report.imported.len(), "new"),
        (report.updated.len(), "updated"),
        (report.unchanged.len(), "unchanged"),
        (report.kept.len(), "left as you have them"),
        (report.not_supported.len(), "not supported"),
        (report.invalid.len(), "invalid"),
    ];
    let said: Vec<String> = counts
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
    let mut text = format!("Catalogues in {}: {}.", import.from, said.join(", "));
    if said.is_empty() {
        text = format!("Catalogues in {}.", import.from);
    }
    match &import.used {
        // Nothing but No-Intro lists, and those are not in use yet.
        Some(found) if *found == Use::default() && import.no_intro_open > 0 => {}
        Some(found) => {
            text.push_str(&format!(
                " {} are used to identify your games now, {} are not.",
                found.used,
                found.not_used.len()
            ));
            if !found.waiting.is_empty() {
                text.push_str(&format!(
                    " {} are waiting for you to choose their system.",
                    found.waiting.len()
                ));
            }
        }
        None => text.push_str(" Finding out which of them can identify your games\u{2026}"),
    }
    if import.no_intro_open > 0 {
        text.push_str(&format!(
            " {} from No-Intro are not in use yet.",
            import.no_intro_open
        ));
    }
    text
}

pub(super) fn show(ui: &mut egui::Ui, import: &ListsImport) {
    ui.label(sentence(import));
    let report = &import.report;
    egui::CollapsingHeader::new("Show which")
        .id_salt(("lists-import", &import.from))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("lists-import-names", &import.from))
                .boxed(260.0)
                .show(ui, |ui| {
                    let none = Vec::new();
                    let not_used = import.used.as_ref().map_or(&none, |found| &found.not_used);
                    let waiting = import.used.as_ref().map_or(&none, |found| &found.waiting);
                    for (heading, names) in [
                        ("Waiting for your choice of system", waiting),
                        ("Not used to identify games", not_used),
                        ("Invalid", &report.invalid),
                        ("Not supported", &report.not_supported),
                        ("Left as you have them", &report.kept),
                        ("Older revision also in use", &report.older),
                    ] {
                        if !names.is_empty() {
                            ui.strong(heading);
                        }
                        for (name, why) in names {
                            ui.add(egui::Label::new(format!("{name}: {why}")).wrap());
                        }
                    }
                    for (heading, names) in [
                        ("Updated", &report.updated),
                        ("Imported", &report.imported),
                        ("Unchanged", &report.unchanged),
                    ] {
                        if !names.is_empty() {
                            ui.strong(heading);
                            ui.add(egui::Label::new(names.join("\n")).wrap());
                        }
                    }
                });
        });
}
