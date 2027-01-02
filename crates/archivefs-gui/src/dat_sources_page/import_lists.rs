//! A folder or a ZIP of catalogues in one press: every list in it is read,
//! compared with the ones in use, given its system and used, and the page says
//! what became of each. No-Intro's lists go on to the No-Intro pack import.
use super::add_any::PackVerdict;
use super::*;
use archivefs_core::dat::catalogue_import::{
    self, ImportReport, ListsRead, read_lists, why_not_supported,
};

/// What the last import brought, for the page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ListsImport {
    /// The folder or ZIP, without where it is.
    pub(crate) from: String,
    pub(crate) report: ImportReport,
    /// No-Intro lists that are still being read, or wait for an answer.
    pub(crate) no_intro_open: usize,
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
            || self.no_intro_question.is_some()
        {
            return;
        }
        let looked_at = &self.update_all.folders_looked_at;
        let Some(path) = self
            .saved
            .entries()
            .iter()
            .filter(|entry| entry.kind == DatSourceKind::Folder && entry.enabled)
            .filter(|entry| entry.health.state() == DatHealthState::NotChecked)
            .map(|entry| entry.path.clone())
            .find(|path| !looked_at.contains(path))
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

    pub(super) fn import_lists(&mut self, path: PathBuf) {
        // The import saves the list, and with it what nobody has decided yet.
        if self.is_dirty() {
            self.action_error = Some("Save or discard your changes to the list first.".to_string());
            return;
        }
        self.update_all.lists_import = None;
        self.update_all.pack_notice = None;
        self.no_intro_question = None;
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
        let read = match read {
            Ok(read) => read,
            Err(why) => {
                self.action_error = Some(format!("Nothing was added from {from}: {why}."));
                return;
            }
        };
        if read.report == ImportReport::default() && read.no_intro == 0 {
            self.action_error = Some(format!("There is no catalogue in {from}."));
            return;
        }
        let whole_folder = catalogue_import::folder_taken_in(&mut self.saved.clone(), &path) > 0;
        if (!read.lists.is_empty() || whole_folder)
            && let Err(why) = self.enter_lists(&path, &read)
        {
            self.action_error = Some(format!("Nothing was added from {from}: {why}"));
            return;
        }
        self.update_all.lists_import = Some(Arc::new(ListsImport {
            from,
            report: read.report,
            no_intro_open: read.no_intro,
        }));
        if read.no_intro > 0 {
            self.apply(DatSourcesPageAction::ChooseNoIntroPack { path });
            self.use_chosen_no_intro_pack();
            if self.tosec_job.is_some() {
                // The lists are checked together, once that is done.
                return;
            }
        }
        self.check_imported_lists();
    }

    fn enter_lists(&mut self, path: &Path, read: &ListsRead) -> Result<(), String> {
        if self.is_dirty() {
            return Err("the list was changed meanwhile. Save it and add them again.".into());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let mut next = self.saved.clone();
        let left_off = catalogue_import::enter(
            &mut next,
            &read.lists,
            &now.as_nanos().to_string(),
            now.as_secs(),
            path,
        )?;
        catalogue_import::folder_taken_in(&mut next, path);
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
        self.remember_left_off_pack_catalogues(&left_off);
        Ok(())
    }

    /// Checks the lists that were added, and saves that, so that the systems
    /// that are certain are set.
    pub(super) fn check_imported_lists(&mut self) {
        let clean = !self.is_dirty();
        self.start_validate_matching(true);
        self.pack_checks_autosave = clean && self.job.is_some();
    }

    /// Adds the No-Intro lists to what the import says, once it is settled what
    /// becomes of them.
    pub(super) fn report_no_intro_lists(&mut self, verdict: &PackVerdict) {
        let Some(import) = self.update_all.lists_import.as_mut() else {
            return;
        };
        let import = Arc::make_mut(import);
        let Some(staged) = self.no_intro_staged.as_ref() else {
            return;
        };
        let report = &mut import.report;
        let damaged = staged.rejected.iter().filter(|one| one.damaged);
        for one in damaged {
            import.no_intro_open = import.no_intro_open.saturating_sub(1);
            report
                .invalid
                .push((one.member.clone(), one.reason.clone()));
        }
        let mine = self
            .no_intro_installed
            .as_ref()
            .map_or(&[][..], |mine| mine.accepted.as_slice());
        let left = std::mem::take(&mut import.no_intro_open);
        // The lists of yours that are not in the pack stay, and were not in
        // what was chosen; they come last.
        for list in staged.accepted.iter().take(left) {
            let name = list.system_name.clone();
            let same =
                |one: &&archivefs_core::identity_source::no_intro::NoIntroPackMemberInspection| {
                    one.system_name == list.system_name && one.variant == list.variant
                };
            if catalogue_import::no_system_known(&name, None) {
                report.no_system.push(name.clone());
            }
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
        (report.imported.len(), "imported"),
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
    if !report.no_system.is_empty() {
        text.push_str(&format!(
            " For {} of them no system is known: files can be checked against them, but they name no game by themselves.",
            report.no_system.len()
        ));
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
        .id_salt("lists-import")
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("lists-import-names")
                .max_height(260.0)
                .show(ui, |ui| {
                    for (heading, names) in [
                        ("Invalid", &report.invalid),
                        ("Not supported", &report.not_supported),
                        ("Left as you have them", &report.kept),
                    ] {
                        if !names.is_empty() {
                            ui.strong(heading);
                        }
                        for (name, why) in names {
                            ui.add(egui::Label::new(format!("{name}: {why}")).wrap());
                        }
                    }
                    for (heading, names) in [
                        ("No system known", &report.no_system),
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
