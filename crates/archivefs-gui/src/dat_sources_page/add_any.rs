//! One way in for every catalogue: a ZIP, a DAT file or a folder. What it is
//! shows its contents, never its name, and then the import that has always
//! been there for it does the work.
use super::*;
use archivefs_core::dat::pack_detect::{DetectedPackKind, classify_entries};
use archivefs_core::source_availability::{Bounded, StorageWatch};
use archivefs_core::zip_open::{NameReader, ZipNames};
use std::io::Read as _;

/// Enough of a DAT file for its header.
const HEADER_BYTES: u64 = 16 * 1024;
const NAMES_TIME: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Added {
    TosecPack,
    NoIntroPack,
    /// FBNeo's own list, which EmuWiz keeps versions of.
    Fbneo,
    File,
    Folder,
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
            Added::Folder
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
                DetectedPackKind::NoIntro => Added::NoIntroPack,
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
            // A few lists chosen on No-Intro's site; its import looks at each.
            _ => Ok(Added::NoIntroPack),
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
    Ok(if names_itself {
        Added::Fbneo
    } else {
        Added::File
    })
}

impl DatSourcesPageState {
    /// Finds out off the window's thread what was chosen; the import follows.
    pub(super) fn add_catalogues(&mut self, path: PathBuf) {
        self.action_error = None;
        self.no_intro_question = None;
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
        let action = match what {
            Err(why) => {
                self.action_error = Some(why);
                return;
            }
            Ok(Added::NoIntroPack) => {
                self.apply(DatSourcesPageAction::ChooseNoIntroPack { path });
                DatSourcesPageAction::UseChosenNoIntroPack
            }
            Ok(Added::TosecPack) => DatSourcesPageAction::ImportTosecPackOneStep { path },
            Ok(Added::Fbneo) if self.managed_sources.fbneo_entry().is_some() => {
                DatSourcesPageAction::ImportManagedFbneo { path }
            }
            Ok(Added::Fbneo | Added::File) => DatSourcesPageAction::ImportCatalogueFile { path },
            Ok(Added::Folder) => DatSourcesPageAction::AddFolder { path },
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

    /// The pack was read: use it, or say why not.
    pub(super) fn no_intro_pack_read(&mut self) {
        if !std::mem::take(&mut self.no_intro_one_press) || self.no_intro_action_error.is_some() {
            return;
        }
        self.no_intro_selected_pack = None;
        match self.no_intro_staged_comparison {
            Some(
                NoIntroPackComparison::NoActiveSnapshot | NoIntroPackComparison::NewerRevision,
            ) => self.apply(DatSourcesPageAction::ActivateNoIntroPack),
            Some(NoIntroPackComparison::SameSnapshot | NoIntroPackComparison::SameRevision) => {
                self.update_all.pack_notice =
                    Some("You already have this No-Intro pack. Nothing was changed.".to_string());
            }
            Some(NoIntroPackComparison::OlderRevision) => {
                self.no_intro_question = Some("This No-Intro pack is older than the one you use.");
            }
            _ => {
                self.no_intro_question = Some(
                    "EmuWiz cannot tell whether this No-Intro pack is newer than the one you use.",
                );
            }
        }
    }
}
