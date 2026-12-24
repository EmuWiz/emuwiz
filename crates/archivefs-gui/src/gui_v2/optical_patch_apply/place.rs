//! Where patched copies go. By default EmuWiz's own folder: the player's game
//! folders are only read. That folder (or another the person chose) is an
//! ordinary game folder, so a finished copy appears in the library.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use archivefs_core::source_availability::{MAX_LIST_NAMES, SourceProber};
use eframe::egui;

/// Where one disc's copies go and where its records are looked for.
#[derive(Clone, Debug)]
pub(super) struct Place {
    /// The system's folder name inside `root`; `None` only in tests.
    pub(super) system: Option<&'static str>,
    /// The folder the person chose instead of EmuWiz's own.
    pub(super) chosen: Option<PathBuf>,
    /// The folder that holds the game: copies made by earlier versions are
    /// recorded there. Never written by default.
    pub(super) beside: PathBuf,
    /// What an undo record names for this game: its ZIP, folder or GDI.
    pub(super) bound: PathBuf,
}

fn own_root() -> Result<PathBuf, String> {
    archivefs_core::app_dirs::data_dir()
        .map(|data| data.join("derived-patches").join("games"))
        .map_err(|error| error.to_string())
}

fn chosen_id() -> egui::Id {
    egui::Id::new("optical_patch_apply_chosen_folder")
}

pub(super) fn chosen(ctx: &egui::Context) -> Option<PathBuf> {
    ctx.data(|data| data.get_temp::<PathBuf>(chosen_id()))
}

/// The row that shows and changes the folder. True when it changed.
pub(super) fn show(ui: &mut egui::Ui, place: &Place) -> bool {
    let mut changed = false;
    match place.folder() {
        Ok(folder) => {
            ui.label(format!("The patched copy goes to: {}", folder.display()));
            ui.label("The copy shows up in your library. If this folder is not in your game folders yet, EmuWiz adds it.");
        }
        Err(error) => {
            ui.colored_label(ui.visuals().warn_fg_color, error);
        }
    }
    ui.horizontal_wrapped(|ui| {
        let clicked = ui
            .button("Choose another folder")
            .on_hover_text("If the folder is not in your game folders yet, EmuWiz adds it so the copy can be played.")
            .clicked();
        if let Some(folder) = crate::ui::picker::Dialog::new()
            .of(("optical_patch_place", &place.bound))
            .pick_folder_if(ui.ctx(), clicked)
        {
            ui.ctx()
                .data_mut(|data| data.insert_temp(chosen_id(), folder));
            changed = true;
        }
        if place.chosen.is_some() && ui.button("Use EmuWiz's own folder").clicked() {
            ui.ctx()
                .data_mut(|data| data.remove_temp::<PathBuf>(chosen_id()));
            changed = true;
        }
    });
    changed
}

impl Place {
    pub(super) fn root(&self) -> Result<PathBuf, String> {
        match (&self.chosen, self.system) {
            (Some(folder), _) => Ok(folder.clone()),
            (None, Some(_)) => own_root(),
            (None, None) => Ok(self.beside.clone()),
        }
    }

    fn inside(&self, root: PathBuf) -> PathBuf {
        match self.system {
            Some(system)
                if !root
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(system)) =>
            {
                root.join(system)
            }
            _ => root,
        }
    }

    /// `inside`, spelled the way the folder is on the drive: "saturn" and
    /// "Saturn" are one folder on some drives, and two spellings would list
    /// its games twice. Call on a worker.
    fn on_drive(&self, prober: &SourceProber, root: PathBuf) -> PathBuf {
        let folder = self.inside(root.clone());
        let (Some(system), true) = (self.system, folder != root) else {
            return folder;
        };
        prober
            .list_bounded(&root, MAX_LIST_NAMES)
            .answered()
            .and_then(|listing| spelled(&listing.names, system).map(|name| root.join(name)))
            .unwrap_or(folder)
    }

    /// The folder new copies are made in. Nothing is read or created.
    pub(super) fn folder(&self) -> Result<PathBuf, String> {
        self.root().map(|root| self.inside(root))
    }

    /// Makes that folder ready, with every link resolved: Core refuses to
    /// write through a link. Call on a worker.
    pub(super) fn prepare(&self) -> Result<PathBuf, String> {
        let root = self.root()?;
        if root.starts_with(&self.bound) {
            return Err(
                "The patched copy cannot go inside the game's own folder. Choose another folder. \
                 Nothing was changed."
                    .into(),
            );
        }
        let folder = self.on_drive(&SourceProber::live(), root);
        std::fs::create_dir_all(&folder)
            .and_then(|()| std::fs::canonicalize(&folder))
            .and_then(|folder| {
                if self.chosen.is_some() {
                    remember(&folder)?;
                }
                Ok(folder)
            })
            .map_err(|error| {
                format!(
                    "The folder for the patched copy ({}) cannot be used: {error}. Nothing was \
                     changed.",
                    folder.display()
                )
            })
    }

    /// For the Preview: why a copy in `home` will not show up in the library
    /// by itself, if so. Changes nothing. Call on a worker.
    pub(super) fn preview_note(&self, home: &Path) -> Option<String> {
        self.system?;
        match relation(&archivefs_core::default_config_path().ok()?, home)? {
            Relation::Around(folder) => Some(super::not_added(&folder)),
            Relation::SwitchedOff(folder) => Some(super::switched_off(&folder)),
            Relation::Own(_) | Relation::Inside | Relation::New(_) => None,
        }
    }

    /// Every folder that may hold a copy of this disc: the one in use,
    /// EmuWiz's own, those chosen before, the game folders, and beside the
    /// game. One whose drive doesn't answer is left out. Call on a worker.
    pub(super) fn searched(&self) -> Vec<PathBuf> {
        let prober = SourceProber::live();
        let mut roots = vec![self.beside.clone()];
        roots.extend(self.root().map(|root| self.on_drive(&prober, root)));
        if self.system.is_some() {
            roots.extend(own_root().map(|root| self.on_drive(&prober, root)));
            roots.extend(remembered());
            for source in archivefs_core::load_source_folder_configs_default().unwrap_or_default() {
                roots.push(self.on_drive(&prober, source.path));
            }
        }
        let mut found = Vec::new();
        for folder in roots.iter().filter_map(|root| real(&prober, root)) {
            if !found.contains(&folder) {
                found.push(folder);
            }
        }
        found
    }

    /// Brings the library up to date after `destination` appeared or went,
    /// when that is quick. A folder already inside a game folder is never
    /// added again (its games would be listed twice): only the new copy in it
    /// is listed, or taken off the list. Call on a worker.
    pub(super) fn update_library(&self, destination: &Path) -> LibraryUpdate {
        let (true, Ok(config), Ok(database)) = (
            self.system.is_some(),
            archivefs_core::default_config_path(),
            archivefs_core::default_database_path(),
        ) else {
            return LibraryUpdate::Later;
        };
        update_library_at(&config, &database, destination)
    }
}

/// The name among `names` that is `system`: exactly, or else in other case.
pub(super) fn spelled(names: &[std::ffi::OsString], system: &str) -> Option<std::ffi::OsString> {
    names
        .iter()
        .find(|name| *name == system)
        .or_else(|| {
            names
                .iter()
                .filter(|name| name.eq_ignore_ascii_case(system))
                .min()
        })
        .cloned()
}

/// Whether the library has an entry in `folder` that is not marked missing.
fn is_listed(database: &Path, folder: &Path) -> bool {
    archivefs_core::Database::open_read_only(database)
        .and_then(|database| database.load_archives())
        .is_ok_and(|rows| {
            rows.iter().any(|row| {
                row.last_verified_missing_at.is_none() && row.absolute_path.starts_with(folder)
            })
        })
}

/// What the library shows after a copy appeared or went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LibraryUpdate {
    /// It was read again: it shows the change.
    Read,
    /// The next "Search for Games" shows the change.
    Later,
    /// The copy is gone and no entry for it was found.
    NoneFound,
    /// This folder holds one of the game folders, so it was not added.
    NotAdded(PathBuf),
    /// The copy is in this game folder, which is switched off.
    SwitchedOff {
        folder: PathBuf,
        /// The library has it from when the folder was switched on.
        listed: bool,
    },
}

/// How a folder for copies relates to the game folders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Relation {
    /// EmuWiz's own folder, already a game folder: small enough to search.
    Own(PathBuf),
    /// Inside a game folder that is switched on.
    Inside,
    /// Inside (or exactly) this game folder, which is switched off.
    SwitchedOff(PathBuf),
    /// This folder is no game folder but holds one.
    Around(PathBuf),
    /// This folder is new to the library.
    New(PathBuf),
}

/// `path` with every link resolved, unless its drive doesn't answer.
fn real(prober: &SourceProber, path: &Path) -> Option<PathBuf> {
    prober
        .probe(path)
        .availability
        .playable()
        .then(|| std::fs::canonicalize(path).ok())
        .flatten()
}

/// Changes nothing. Switched-off game folders count too: their games stay
/// listed, so adding a folder inside one would list those games twice.
pub(super) fn relation(config: &Path, home: &Path) -> Option<Relation> {
    let sources = if config.exists() {
        archivefs_core::load_source_folder_configs_from(config).ok()?
    } else {
        Vec::new()
    };
    let prober = SourceProber::live();
    // Each game folder as it is written and as it really is.
    let sources: Vec<_> = sources
        .into_iter()
        .map(|source| {
            let real = real(&prober, &source.path);
            (source, real)
        })
        .collect();
    let own = own_root()
        .ok()
        .and_then(|root| std::fs::canonicalize(root).ok())
        .filter(|root| home.starts_with(root));
    // The innermost game folder around it decides, as in a search.
    let around = sources
        .iter()
        .filter_map(|(source, real)| {
            [Some(&source.path), real.as_ref()]
                .into_iter()
                .flatten()
                .filter(|folder| home.starts_with(folder))
                .map(|folder| folder.components().count())
                .max()
                .map(|depth| (depth, source, real))
        })
        .max_by_key(|(depth, ..)| *depth);
    if let Some((_, source, real)) = around {
        return Some(if !source.enabled {
            Relation::SwitchedOff(source.path.clone())
        } else if own.is_some() && *real == own {
            Relation::Own(source.path.clone())
        } else {
            Relation::Inside
        });
    }
    let new = own.as_deref().unwrap_or(home);
    let holds_one = sources.iter().any(|(source, real)| {
        source.path.starts_with(new) || real.as_ref().is_some_and(|real| real.starts_with(new))
    });
    Some(if holds_one {
        Relation::Around(new.to_owned())
    } else {
        Relation::New(new.to_owned())
    })
}

pub(super) fn update_library_at(
    config: &Path,
    database: &Path,
    destination: &Path,
) -> LibraryUpdate {
    let Some(relation) = destination.parent().and_then(|home| relation(config, home)) else {
        return LibraryUpdate::Later;
    };
    let scan = |folder: &Path| match archivefs_core::scan_source_folder_at(
        config,
        database,
        folder,
        "patched-copy",
    ) {
        Ok(_) => LibraryUpdate::Read,
        Err(_) => LibraryUpdate::Later,
    };
    match relation {
        Relation::Own(folder) => scan(&folder),
        // Only the copy's own folder and its entries are looked at: the game
        // folder around it may be large.
        Relation::Inside => {
            if std::fs::symlink_metadata(destination).is_ok() {
                return match archivefs_core::list_new_folder_at(config, database, destination) {
                    Ok(_) => LibraryUpdate::Read,
                    Err(_) => LibraryUpdate::Later,
                };
            }
            match archivefs_core::unlist_removed_folder_at(config, database, destination) {
                Ok(0) => LibraryUpdate::NoneFound,
                Ok(_) => LibraryUpdate::Read,
                Err(_) => LibraryUpdate::Later,
            }
        }
        Relation::SwitchedOff(folder) => LibraryUpdate::SwitchedOff {
            folder,
            listed: is_listed(database, destination),
        },
        Relation::Around(folder) => LibraryUpdate::NotAdded(folder),
        // Undo never adds a game folder: there is no copy to list.
        Relation::New(folder) if !destination.is_dir() => LibraryUpdate::NotAdded(folder),
        Relation::New(folder) => {
            match archivefs_core::add_source_folder_at(config, database, &folder) {
                Ok(added) => scan(&added.path),
                Err(_) => LibraryUpdate::Later,
            }
        }
    }
}

/// Folders the person chose earlier, so their copies are still found (and can
/// be undone) after EmuWiz was closed. One path per line.
fn remembered_file() -> Result<PathBuf, String> {
    archivefs_core::app_dirs::data_dir()
        .map(|data| data.join("derived-patches").join("chosen-folders.txt"))
        .map_err(|error| error.to_string())
}

const MAX_REMEMBERED: usize = 64;

fn remembered() -> Vec<PathBuf> {
    let bytes = remembered_file()
        .ok()
        .and_then(|file| std::fs::read(file).ok())
        .unwrap_or_default();
    // Line by line, so a damaged line never hides the others.
    bytes
        .split(|byte| *byte == b'\n')
        .rev()
        .map(|line| PathBuf::from(std::ffi::OsStr::from_bytes(line)))
        .filter(|path| path.is_absolute())
        .take(MAX_REMEMBERED)
        .collect()
}

fn remember(folder: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let name = folder.as_os_str().as_bytes();
    if name.contains(&b'\n') {
        return Err(std::io::Error::other("its name contains a line break"));
    }
    if remembered().iter().any(|known| known == folder) {
        return Ok(());
    }
    let file = remembered_file().map_err(std::io::Error::other)?;
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // A line cut off earlier must not swallow this one.
    let cut_off = std::fs::read(&file).is_ok_and(|old| old.last().is_some_and(|b| *b != b'\n'));
    let mut line = Vec::new();
    if cut_off {
        line.push(b'\n');
    }
    line.extend_from_slice(name);
    line.push(b'\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?
        .write_all(&line)
}
