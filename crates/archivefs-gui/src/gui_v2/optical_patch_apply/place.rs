//! Where patched copies go. By default EmuWiz's own folder: the player's game
//! folders are only read. That folder (or another the person chose) is an
//! ordinary game folder, so a finished copy appears in the library.

use std::path::{Path, PathBuf};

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
            ui.label("EmuWiz adds this folder to your game folders, so the copy shows up in your library.");
        }
        Err(error) => {
            ui.colored_label(ui.visuals().warn_fg_color, error);
        }
    }
    ui.horizontal_wrapped(|ui| {
        let clicked = ui
            .button("Choose another folder")
            .on_hover_text("EmuWiz adds the folder to your game folders so the copy can be played.")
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
            .map_err(|error| {
                format!(
                    "The folder for the patched copy ({}) cannot be used: {error}. Nothing was \
                     changed.",
                    folder.display()
                )
            })
    }

    /// Every folder that may hold a copy of this disc: the one in use,
    /// EmuWiz's own, the game folders, and beside the game. Call on a worker.
    pub(super) fn searched(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.beside.clone()];
        roots.extend(self.folder());
        if self.system.is_some() {
            roots.extend(own_root().map(|root| self.inside(root)));
            for source in archivefs_core::load_source_folder_configs_default().unwrap_or_default() {
                roots.push(self.inside(source.path));
            }
        }
        let mut found = Vec::new();
        for folder in roots
            .iter()
            .filter_map(|root| std::fs::canonicalize(root).ok())
        {
            if !found.contains(&folder) {
                found.push(folder);
            }
        }
        found
    }

    /// Brings the library up to date after `destination` appeared or went,
    /// when that is quick: EmuWiz's own folder, or a folder new to the
    /// library. True when the library should be read again. Any other folder
    /// is left to "Search for Games". Call on a worker.
    pub(super) fn update_library(&self, destination: &Path) -> bool {
        if self.system.is_none() {
            return false;
        }
        let canonical = |root: Result<PathBuf, String>| {
            root.ok().and_then(|root| std::fs::canonicalize(root).ok())
        };
        let own = canonical(own_root()).filter(|root| destination.starts_with(root));
        let Some(root) = own
            .clone()
            .or_else(|| canonical(self.root()).filter(|root| destination.starts_with(root)))
        else {
            return false;
        };
        let Ok(sources) = archivefs_core::load_source_folder_configs_default() else {
            return false;
        };
        let known = sources.iter().any(|source| source.path == root);
        if known && own.is_none() {
            return false;
        }
        if !known && archivefs_core::add_source_folder_default(&root).is_err() {
            return false;
        }
        archivefs_core::scan_source_folder_default(&root).is_ok()
    }
}
