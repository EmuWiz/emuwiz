//! Where patched copies go. By default EmuWiz's own folder: the player's game
//! folders are only read. That folder (or another the person chose) is an
//! ordinary game folder, so a finished copy appears in the library.

use std::path::{Path, PathBuf};

use archivefs_core::source_availability::SourceProber;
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
        let folder = self.inside(root);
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

    /// Every folder that may hold a copy of this disc: the one in use,
    /// EmuWiz's own, those chosen before, the game folders, and beside the
    /// game. One whose drive doesn't answer is left out. Call on a worker.
    pub(super) fn searched(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.beside.clone()];
        roots.extend(self.folder());
        if self.system.is_some() {
            roots.extend(own_root().map(|root| self.inside(root)));
            roots.extend(remembered());
            for source in archivefs_core::load_source_folder_configs_default().unwrap_or_default() {
                roots.push(self.inside(source.path));
            }
        }
        let prober = SourceProber::live();
        let mut found = Vec::new();
        for folder in roots.iter().filter_map(|root| real(&prober, root)) {
            if !found.contains(&folder) {
                found.push(folder);
            }
        }
        found
    }

    /// Brings the library up to date after `destination` appeared or went,
    /// when that is quick: EmuWiz's own folder, or a folder new to the
    /// library. A folder already inside a game folder is never added again:
    /// its games would be listed twice. Call on a worker.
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

/// What the library shows after a copy appeared or went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LibraryUpdate {
    /// It was read again: it shows the change.
    Read,
    /// The next "Search for Games" shows the change.
    Later,
    /// This folder holds one of the game folders, so it was not added.
    NotAdded(PathBuf),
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

pub(super) fn update_library_at(
    config: &Path,
    database: &Path,
    destination: &Path,
) -> LibraryUpdate {
    let (Some(home), Ok(sources)) = (
        destination.parent(),
        archivefs_core::load_source_folder_configs_from(config),
    ) else {
        return LibraryUpdate::Later;
    };
    let prober = SourceProber::live();
    // Each game folder as it is written and as it really is.
    let sources: Vec<(PathBuf, Option<PathBuf>)> = sources
        .into_iter()
        .filter(|source| source.enabled)
        .map(|source| {
            let real = real(&prober, &source.path);
            (source.path, real)
        })
        .collect();
    let own = own_root()
        .ok()
        .and_then(|root| std::fs::canonicalize(root).ok())
        .filter(|root| home.starts_with(root));
    let scan = |folder: &Path| match archivefs_core::scan_source_folder_at(
        config,
        database,
        folder,
        "patched-copy",
    ) {
        Ok(_) => LibraryUpdate::Read,
        Err(_) => LibraryUpdate::Later,
    };
    if let Some((path, _)) = sources
        .iter()
        .find(|(_, real)| real.is_some() && *real == own)
    {
        return scan(path);
    }
    let either = |source: &(PathBuf, Option<PathBuf>), test: &dyn Fn(&Path) -> bool| {
        test(&source.0) || source.1.as_deref().is_some_and(test)
    };
    if sources
        .iter()
        .any(|source| either(source, &|folder| home.starts_with(folder)))
    {
        return LibraryUpdate::Later;
    }
    let new = own.as_deref().unwrap_or(home);
    if sources
        .iter()
        .any(|source| either(source, &|folder| folder.starts_with(new)))
    {
        return LibraryUpdate::NotAdded(new.to_owned());
    }
    match archivefs_core::add_source_folder_at(config, database, new) {
        Ok(added) => scan(&added.path),
        Err(_) => LibraryUpdate::Later,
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
    let text = remembered_file()
        .ok()
        .and_then(|file| std::fs::read_to_string(file).ok())
        .unwrap_or_default();
    text.lines()
        .rev()
        .filter(|line| !line.is_empty())
        .take(MAX_REMEMBERED)
        .map(PathBuf::from)
        .collect()
}

fn remember(folder: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let refuse = |why: &str| std::io::Error::other(why.to_owned());
    let line = folder
        .to_str()
        .filter(|text| !text.contains(['\n', '\r']))
        .ok_or_else(|| refuse("its name has characters EmuWiz cannot save"))?;
    if remembered().iter().any(|known| known == folder) {
        return Ok(());
    }
    let file = remembered_file().map_err(|error| refuse(&error))?;
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?
        .write_all(format!("{line}\n").as_bytes())
}
