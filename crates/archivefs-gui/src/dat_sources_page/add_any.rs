//! One way in for every catalogue: a ZIP, a DAT file or a folder. What it is
//! shows its contents, never its name, and then the import that has always
//! been there for it does the work.
use super::*;
use archivefs_core::dat::pack_detect::{DetectedPackKind, classify_entries};
use archivefs_core::source_availability::{Bounded, StorageWatch};
use archivefs_core::zip_open::{NameReader, ZipNames};

/// Enough of a DAT file for its header.
const HEADER_BYTES: u64 = 16 * 1024;
const NAMES_TIME: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Added {
    TosecPack,
    /// A folder or a ZIP with lists of any provider.
    Lists,
    /// FBNeo's own list, which EmuWiz keeps versions of.
    Fbneo,
    /// The list of installed Amiga games, whose packages are checked whole.
    Whdload,
    File,
}

/// What `path` is. Reads names and one header only.
pub(super) fn recognise(path: &Path, storage: &StorageWatch) -> Result<Added, String> {
    let shown = path.file_name().unwrap_or_default().to_string_lossy();
    match storage.stat_waiting(path, true) {
        Bounded::Answered(_) => {}
        Bounded::Absent => return Err(format!("{shown} is not there now.")),
        Bounded::Unreadable(_) => return Err(format!("{shown} cannot be read.")),
        _ => return Err(format!("The drive {shown} is on does not answer.")),
    }
    if path.is_dir() {
        // An unpacked TOSEC release has TOSEC, TOSEC-ISO and TOSEC-PIX.
        let release = std::fs::read_dir(path)
            .map_err(|error| format!("{shown} cannot be read: {error}"))?
            .flatten()
            .take(4096)
            .any(|entry| {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                matches!(&*name, "tosec" | "tosec-iso" | "tosec-pix") && entry.path().is_dir()
            });
        return Ok(if release {
            Added::TosecPack
        } else {
            Added::Lists
        });
    }
    let zip = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
    if zip {
        let reader = NameReader::new(NAMES_TIME, Arc::default());
        let names = match reader.names(path) {
            ZipNames::Listed(names) => names,
            ZipNames::NoDirectory => {
                return Err(format!("{shown} is damaged or no ZIP file."));
            }
            ZipNames::NotAnswered => {
                return Err(format!("{shown} could not be read in time. Try again."));
            }
        };
        if let Some((kind, _)) = classify_entries(names.iter().map(String::as_str)) {
            return Ok(match kind {
                DetectedPackKind::Tosec => Added::TosecPack,
                DetectedPackKind::NoIntro => Added::Lists,
            });
        }
        let lists: Vec<_> = names
            .iter()
            .map(|name| name.to_ascii_lowercase())
            .filter(|name| name.ends_with(".dat") || name.ends_with(".xml"))
            .collect();
        return match lists.len() {
            0 => Err(format!("There is no catalogue in {shown}.")),
            _ if lists.iter().any(|name| name.starts_with("tosec")) => Ok(Added::TosecPack),
            _ => Ok(Added::Lists),
        };
    }
    let mut header = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(HEADER_BYTES).read_to_end(&mut header))
        .map_err(|error| format!("{shown} cannot be read: {error}"))?;
    let header = String::from_utf8_lossy(&header).to_ascii_lowercase();
    let names_itself = header
        .split_once("<name>")
        .and_then(|(_, rest)| rest.split_once("</name>"))
        .is_some_and(|(name, _)| name.contains("fbneo") || name.contains("finalburn neo"));
    let whdload = header.trim_start().starts_with("clrmamepro")
        && header.lines().take(20).any(|line| {
            line.trim().split_once(' ').is_some_and(|(key, name)| {
                key == "name" && name.trim().trim_matches('"') == "commodore - amiga - whdload"
            })
        });
    Ok(if whdload {
        Added::Whdload
    } else if names_itself {
        Added::Fbneo
    } else {
        Added::File
    })
}

impl DatSourcesPageState {
    /// Finds out off the window's thread what was chosen; the import follows.
    pub(super) fn add_catalogues(&mut self, path: PathBuf) {
        self.action_error = None;
        if self.update_all.taking_in.is_none() {
            self.no_intro_question = None;
        }
        if self.is_busy() {
            self.action_error =
                Some("Wait for the running catalogue work to finish first.".to_string());
            return;
        }
        let storage = self.storage.clone();
        self.start_tosec_worker("Looking at what you chose.", move || {
            let what = recognise(&path, &storage);
            tosec_job::TosecJobResult::Recognised { path, what }
        });
    }

    pub(super) fn add_recognised(&mut self, path: PathBuf, what: Result<Added, String>) {
        // Nobody chose this one just now: only lists are taken in, and a drive
        // that is away is no news.
        let by_itself = self.update_all.taking_in.take().is_some();
        if by_itself && !matches!(what, Ok(Added::Lists)) {
            return;
        }
        let action = match what {
            Err(why) => {
                self.action_error = Some(why);
                return;
            }
            Ok(Added::Lists) => {
                self.import_lists(path, by_itself);
                return;
            }
            Ok(Added::Whdload) => {
                self.add_whdload_and_save(path);
                return;
            }
            Ok(Added::TosecPack) => DatSourcesPageAction::ImportTosecPackOneStep { path },
            Ok(Added::Fbneo) if self.managed_sources.fbneo_entry().is_some() => {
                DatSourcesPageAction::ImportManagedFbneo { path }
            }
            Ok(Added::Fbneo | Added::File) => DatSourcesPageAction::ImportCatalogueFile { path },
        };
        self.apply(action);
    }

    /// Reads the chosen No-Intro pack and uses it, when it is certain that it
    /// is the newer one. Otherwise the page asks.
    pub(super) fn use_chosen_no_intro_pack(&mut self) {
        // Its use saves the list, and with it what nobody has decided yet.
        if self.is_dirty() {
            self.action_error = Some("Save or discard your changes to the list first.".to_string());
            return;
        }
        self.no_intro_question = None;
        self.stage_no_intro_pack();
        self.no_intro_one_press = self.tosec_job.is_some();
    }

    /// The Amiga list under its own name, which its checks go by, and saved in
    /// the same press like any other file.
    fn add_whdload_and_save(&mut self, path: PathBuf) {
        let clean = !self.is_dirty();
        let id = self.draft.suggest_id(&path);
        self.add_whdload_catalogue(path);
        if self.action_error.is_some() {
            return;
        }
        self.start_validate(id.clone());
        if clean && self.job.is_some() {
            self.import_autosave = Some(id);
        }
    }

    /// The pack was read: use it, or say why not.
    pub(super) fn no_intro_pack_read(&mut self) {
        if !std::mem::take(&mut self.no_intro_one_press) {
            return;
        }
        if self.no_intro_action_error.is_some() {
            self.check_imported_lists();
            return;
        }
        self.no_intro_selected_pack = self.update_all.pack_offered.take();
        let verdict = judge_no_intro(
            self.no_intro_staged_comparison,
            self.no_intro_installed.as_ref(),
            self.no_intro_staged.as_ref(),
        );
        if matches!(verdict, PackVerdict::Leave(_)) {
            self.report_no_intro_lists(&verdict);
            self.settle_pack_folder();
        }
        match verdict {
            PackVerdict::Use => {
                self.apply(DatSourcesPageAction::ActivateNoIntroPack);
                return;
            }
            PackVerdict::Leave(why) => self.update_all.pack_notice = Some(why.to_string()),
            PackVerdict::Ask(question) => self.no_intro_question = Some(question),
        }
        self.check_imported_lists();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PackVerdict {
    Use,
    Leave(&'static str),
    Ask(String),
}

/// A No-Intro pack is used without asking when every list it shares with the
/// one in use is as new or newer by the date inside it, at least one is newer,
/// and no list of the one in use is missing from it.
fn judge_no_intro(
    comparison: Option<NoIntroPackComparison>,
    mine: Option<&NoIntroPackInspection>,
    new: Option<&NoIntroPackInspection>,
) -> PackVerdict {
    use NoIntroPackComparison as Is;
    match comparison {
        Some(Is::NoActiveSnapshot) => return PackVerdict::Use,
        Some(Is::OlderRevision) => {
            return PackVerdict::Leave(
                "This No-Intro pack is older than the one you use. Nothing was changed.",
            );
        }
        _ => {}
    }
    const SAME: PackVerdict =
        PackVerdict::Leave("You already have this No-Intro pack. Nothing was changed.");
    if comparison == Some(Is::SameSnapshot) {
        return SAME;
    }
    let (Some(mine), Some(new)) = (mine, new) else {
        return PackVerdict::Ask(
            "EmuWiz cannot tell what the No-Intro pack you use now holds.".to_string(),
        );
    };
    let missing_from = |these: &NoIntroPackInspection, those: &NoIntroPackInspection| {
        let missing: Vec<&str> = these
            .accepted
            .iter()
            .filter(|one| {
                !those.accepted.iter().any(|other| {
                    other.system_name == one.system_name && other.variant == one.variant
                })
            })
            .map(|one| one.system_name.as_str())
            .collect();
        match missing[..] {
            [] => None,
            [one] => Some(format!("one list ({one})")),
            [first, ..] => Some(format!("{} lists, such as {first}", missing.len())),
        }
    };
    if let Some(lost) = missing_from(mine, new) {
        return PackVerdict::Ask(format!(
            "This No-Intro pack does not hold everything you use now: {lost} would no longer be used."
        ));
    }
    match (comparison, missing_from(new, mine)) {
        (Some(Is::NewerRevision), _) => PackVerdict::Use,
        (Some(Is::SameRevision), None) => SAME,
        (Some(Is::SameRevision), Some(more)) => PackVerdict::Ask(format!(
            "This No-Intro pack is as old as yours, but also holds {more}."
        )),
        _ => PackVerdict::Ask(
            "EmuWiz cannot tell whether this No-Intro pack is newer than the one you use."
                .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::identity_source::no_intro::{NoIntroPackMemberInspection, NoIntroVariant};

    fn pack(systems: &[&str]) -> NoIntroPackInspection {
        NoIntroPackInspection {
            pack_sha256: String::new(),
            classification: NoIntroPackClassification::Standard,
            accepted: systems
                .iter()
                .map(|system| NoIntroPackMemberInspection {
                    member: format!("{system}.dat"),
                    system_name: system.to_string(),
                    variant: NoIntroVariant::Unknown,
                    upstream_version: None,
                    artifact_sha256: String::new(),
                    entry_count: 1,
                    rom_count: 1,
                })
                .collect(),
            rejected: Vec::new(),
        }
    }

    #[test]
    fn a_no_intro_pack_replaces_yours_unasked_only_when_newer_and_complete() {
        use NoIntroPackComparison as Is;
        let (one, two) = (pack(&["SNES"]), pack(&["SNES", "GB"]));
        let judge = |is, mine, new| judge_no_intro(Some(is), Some(mine), Some(new));
        assert_eq!(
            judge_no_intro(Some(Is::NoActiveSnapshot), None, Some(&one)),
            PackVerdict::Use
        );
        assert_eq!(judge(Is::NewerRevision, &one, &one), PackVerdict::Use);
        assert_eq!(judge(Is::NewerRevision, &one, &two), PackVerdict::Use);
        for is in [Is::NewerRevision, Is::SameRevision, Is::RevisionUnknown] {
            let PackVerdict::Ask(question) = judge(is, &two, &one) else {
                panic!("{is:?}: a list would be lost without a word");
            };
            assert!(question.contains("one list (GB)"), "{question}");
        }
        for is in [Is::RevisionUnknown, Is::DifferentSnapshot] {
            assert!(matches!(judge(is, &one, &one), PackVerdict::Ask(_)));
        }
        assert!(matches!(
            judge(Is::SameRevision, &one, &two),
            PackVerdict::Ask(_)
        ));
        for is in [Is::SameSnapshot, Is::SameRevision, Is::OlderRevision] {
            assert!(matches!(judge(is, &one, &one), PackVerdict::Leave(_)));
        }
        // What is in use now is not known: never replaced unasked.
        assert!(matches!(
            judge_no_intro(Some(Is::NewerRevision), None, Some(&one)),
            PackVerdict::Ask(_)
        ));
    }

    #[test]
    fn the_one_import_knows_what_was_chosen_by_what_is_in_it() {
        let folder = tempfile::tempdir().unwrap();
        let storage = StorageWatch::shared().clone();
        let known = |name: &str, body: &str| {
            let path = folder.path().join(name);
            std::fs::write(&path, body).unwrap();
            recognise(&path, &storage)
        };
        let whdload = "clrmamepro (\n  name \"Commodore - Amiga - WHDLoad\"\n)\n";
        assert_eq!(known("amiga.dat", whdload), Ok(Added::Whdload));
        let logiqx = |name: &str| {
            format!(
                "<?xml version=\"1.0\"?><datafile><header><name>{name}</name></header></datafile>"
            )
        };
        assert_eq!(
            known("a.dat", &logiqx("FinalBurn Neo - Arcade Games")),
            Ok(Added::Fbneo)
        );
        // The file's name proves nothing, and another list stays another list.
        assert_eq!(
            known("FBNeo WHDLoad.dat", &logiqx("Nintendo - Game Boy")),
            Ok(Added::File)
        );
        assert!(known("notes.zip", "no zip").is_err());
        let release = folder.path().join("release");
        std::fs::create_dir_all(release.join("TOSEC-ISO")).unwrap();
        assert_eq!(recognise(&release, &storage), Ok(Added::TosecPack));
        assert_eq!(recognise(folder.path(), &storage), Ok(Added::Lists));
        assert!(recognise(&folder.path().join("gone.dat"), &storage).is_err());
    }
}
