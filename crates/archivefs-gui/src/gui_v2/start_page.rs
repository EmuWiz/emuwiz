//! The first cards of the Library's start view, remembered from the last
//! complete list so the next start can show them at once: the same games in
//! the same order, with the same total, while the whole list is read.
//!
//! The file holds only Library ids, the total, which view they were for and
//! a stamp of everything that decides a card's title, order and whether it is
//! listed. No path or title is in it. It is used only when every part of the
//! stamp still matches; anything unreadable or different means "not used",
//! and the start reads the whole list as before. The remembered cards are
//! never shown as verified or as available: their catalogue results and
//! storage are checked as for any first rows.

use super::library::{Filter, Library, ReadinessFilter, SortOrder};
use archivefs_core::Database;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Cards remembered: more than any window shows before the list is read.
pub(super) const PAGE: usize = 300;
const FILE: &str = "gui-v2-start-page-v1.json";

/// What decides the cards, their order and the total.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Stamp {
    /// This program: its version and the executable file itself.
    program: String,
    /// Which library database (its full path).
    database: String,
    /// The database's own change counter (rows, systems, sources, scans).
    counter: i64,
    /// EmuWiz's applied renames beside the database (names and sizes).
    renames: String,
    /// Installed games and the hidden ones.
    installed: String,
}

/// The view the cards were for. Only views a start opens with and whose
/// order comes from the library rows alone are remembered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct View {
    platform: String,
    sort: SortOrder,
    one_per_game: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Remembered {
    pub stamp: Stamp,
    pub view: View,
    pub total: usize,
    pub ids: Vec<i64>,
    /// The wide layout's systems rows: (page width, height) when the list was
    /// complete, so the early cards leave that space and do not move down.
    #[serde(default)]
    pub systems: Option<(f32, f32)>,
}

/// The remembered cards, read for this start: shown by the Library shelf
/// only until the real first rows arrive.
pub(super) struct StartPage {
    pub library: super::library::SharedLibrary,
    /// Positions in `library.games`, in the remembered order.
    pub indices: Arc<Vec<usize>>,
    /// The number of games the shelf will list; a live page does not know it.
    pub total: Option<usize>,
    pub view: View,
    /// See [`Remembered::systems`]; a live page does not know it.
    pub systems: Option<(f32, f32)>,
}

impl StartPage {
    /// The cards' ids, in their order.
    pub fn ids(&self) -> Arc<Vec<i64>> {
        Arc::new(
            (self.indices.iter())
                .map(|&index| self.library.games[index].archive.id)
                .collect(),
        )
    }
}

/// The view `filter` shows, if it is one that can be remembered: no search,
/// every game (no readiness, unverified, missing or installed-only view), no
/// collection, and an order made from the rows themselves.
pub(super) fn view_of(filter: &Filter, one_per_game: bool, scoped: bool) -> Option<View> {
    let rows_only_sort = !matches!(filter.sort, SortOrder::YearNewest | SortOrder::YearOldest);
    // One card per game is worked out after the list is read: not yet.
    (!scoped
        && !one_per_game
        && filter.search.trim().is_empty()
        && filter.readiness == ReadinessFilter::All
        && !filter.unverified_only
        && !filter.show_missing
        && !filter.installed_only
        && rows_only_sort)
        .then(|| View {
            platform: filter.platform.clone(),
            sort: filter.sort,
            one_per_game,
        })
}

/// Where the remembered page is kept. A test's own data folder when it has
/// one, as the library database is: tests run side by side in one process,
/// and one shared file would be replaced by another test's page.
pub(super) fn file() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(scope) = archivefs_core::test_environment::current_test_data_scope() {
        return Some(scope.data_dir().join(FILE));
    }
    archivefs_core::app_dirs::data_path(FILE).ok()
}

fn program() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let meta = std::fs::metadata(exe).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(format!(
        "{} {} {}.{}",
        env!("CARGO_PKG_VERSION"),
        meta.len(),
        modified.as_secs(),
        modified.subsec_nanos()
    ))
}

fn renames(database: &Path) -> Option<String> {
    let folder = database
        .parent()?
        .join(archivefs_core::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY);
    let entries = match std::fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some("none".into()),
        Err(_) => return None,
    };
    let mut seen = Vec::new();
    for entry in entries {
        let entry = entry.ok()?;
        let meta = entry.metadata().ok()?;
        let modified = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        seen.push(format!(
            "{:?} {} {}.{}",
            entry.file_name(),
            meta.len(),
            modified.as_secs(),
            modified.subsec_nanos()
        ));
    }
    seen.sort();
    use sha2::Digest;
    Some(
        sha2::Sha256::digest(seen.join("\n").as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

impl Stamp {
    /// This stamp after one change that moved the counter as said, when it was
    /// taken just before that change.
    pub(super) fn after(&self, (before, after): (i64, i64)) -> Option<Self> {
        (self.counter == before).then(|| Self {
            counter: after,
            ..self.clone()
        })
    }
}

/// The stamp of the library at `path` now, read through `database`. `None`
/// when any part cannot be read: then nothing is remembered or used.
pub(super) fn stamp(path: &Path, database: &Database) -> Option<Stamp> {
    Some(Stamp {
        program: program()?,
        database: std::fs::canonicalize(path).ok()?.display().to_string(),
        counter: database.library_change_counter().ok()??,
        renames: renames(path)?,
        installed: database.installed_visibility_stamp().ok()?,
    })
}

pub(super) fn read() -> Option<Remembered> {
    let bytes = std::fs::read(file()?).ok()?;
    let remembered: Remembered = serde_json::from_slice(&bytes).ok()?;
    (remembered.ids.len() <= PAGE && remembered.ids.len() <= remembered.total).then_some(remembered)
}

/// Writes `remembered` whole: a temporary file beside it, then a rename.
#[cfg(test)]
pub(super) fn write(remembered: &Remembered) -> Result<(), String> {
    write_to(&file().ok_or("no data folder is known")?, remembered)
}

/// [`write`] to `target`, found by the caller: a writer thread of its own
/// would not know a test's data folder.
pub(super) fn write_to(target: &Path, remembered: &Remembered) -> Result<(), String> {
    use std::io::Write;
    let folder = target.parent().ok_or("no data folder is known")?;
    let bytes = serde_json::to_vec(remembered).map_err(|error| error.to_string())?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(folder).map_err(|error| error.to_string())?;
    temporary
        .write_all(&bytes)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|error| error.to_string())?;
    temporary
        .persist(target)
        .map_err(|error| error.error.to_string())?;
    Ok(())
}

/// The remembered cards for a start of the library at `path`, when the file
/// was written for exactly the library as it is now. Every remembered id
/// must still be listed, or none is shown.
pub(super) fn for_start(path: &Path) -> Option<StartPage> {
    let remembered = read()?;
    let database = Database::open_read_only(path).ok()?;
    if stamp(path, &database)? != remembered.stamp {
        return None;
    }
    let archives = database
        .load_library_archives_by_ids(&remembered.ids)
        .ok()?;
    if archives.len() != remembered.ids.len() {
        return None;
    }
    let mut library = Library::new(archives);
    library.mark_checks_pending();
    library.mark_storage_pending();
    // Not every row: anything that needs the whole library waits.
    library.arriving = true;
    let indices = (remembered.ids.iter())
        .map(|id| library.by_id.get(id).copied())
        .collect::<Option<Vec<_>>>()?;
    Some(StartPage {
        library: Arc::new(library),
        indices: Arc::new(indices),
        total: Some(remembered.total),
        view: remembered.view,
        systems: remembered.systems,
    })
}

/// Rows read for a live first page: more than a page, so the program's own
/// title order (which differs from the database's for a few names) still
/// finds the first ones.
const LIVE_READ: usize = 400;

/// The first cards of the title view read straight from the database, for a
/// start with no remembered page: in the Library's own title order, without
/// the total (not counted yet), every card checking its catalogue results
/// and storage. The whole list then takes over; where it differs, it wins.
pub(super) fn live(path: &Path) -> Option<StartPage> {
    let database = Database::open_read_only(path).ok()?;
    let ids = database.library_first_page_ids(LIVE_READ).ok()?;
    let mut archives = database.load_library_archives_by_ids(&ids).ok()?;
    // The old side of a recorded rename is listed under its new name (no
    // drive looked at; the whole list decides).
    let renamed: std::collections::HashSet<PathBuf> = path
        .parent()
        .map(|dir| {
            archivefs_core::catalogue_supersession::applied_renames_recorded(
                &dir.join(archivefs_core::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY),
            )
        })
        .unwrap_or_default()
        .for_display()
        .iter()
        .map(|(old, _)| old.clone())
        .collect();
    archives.retain(|archive| !renamed.contains(&archive.absolute_path));
    // Sorted by the Library's own key (title, then id).
    let mut library = Library::new(archives);
    library.mark_checks_pending();
    library.mark_storage_pending();
    // Not every row: anything that needs the whole library waits.
    library.arriving = true;
    let indices = (0..library.games.len().min(PAGE)).collect::<Vec<_>>();
    (!indices.is_empty()).then(|| StartPage {
        library: Arc::new(library),
        indices: Arc::new(indices),
        total: None,
        view: View {
            platform: String::new(),
            sort: SortOrder::TitleAsc,
            one_per_game: false,
        },
        systems: None,
    })
}
