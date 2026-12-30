//! Which games have which pictures, for counting and selecting across the
//! whole library without looking at files per game. A separate, rebuildable
//! file: the library database is not touched. Every call reads or writes the
//! disk, so none of them belongs on the drawing thread.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};

pub const COVERAGE_FILE_NAME: &str = "coverage.sqlite3";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtKind {
    Cover,
    Screenshot,
    Logo,
    Banner,
}

impl ArtKind {
    pub const ALL: [Self; 4] = [Self::Cover, Self::Screenshot, Self::Logo, Self::Banner];

    const fn column(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Screenshot => "screenshot",
            Self::Logo => "logo",
            Self::Banner => "banner",
        }
    }
}

/// What a game has of one kind. Only `Local` and `ToDownload` are genuine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArtState {
    #[default]
    Absent = 0,
    /// Only the console's stand-in picture.
    Placeholder = 1,
    /// A real picture is known and not yet on this computer.
    ToDownload = 2,
    Local = 3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameArt {
    pub archive_id: i64,
    pub system: String,
    /// In the order of [`ArtKind::ALL`].
    pub states: [ArtState; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KindCounts {
    pub local: u64,
    pub to_download: u64,
    pub placeholder: u64,
    pub absent: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CoverageCounts {
    pub total: u64,
    /// In the order of [`ArtKind::ALL`].
    pub kinds: [KindCounts; 4],
    /// Games with no genuine picture of any kind.
    pub no_artwork: u64,
    /// Games lacking a genuine picture of at least one kind.
    pub incomplete: u64,
}

/// A selection that can be kept and counted instead of a list of ids.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CoverageFilter {
    pub system: Option<String>,
    /// Games lacking a genuine picture of any of these; empty: all games.
    pub missing: Vec<ArtKind>,
    /// Only games with no genuine picture at all.
    pub no_artwork: bool,
}

const GENUINE: u8 = ArtState::ToDownload as u8;
const NONE: &str = "max(cover, screenshot, logo, banner) < 2";
const INCOMPLETE: &str = "min(cover, screenshot, logo, banner) < 2";

pub struct CoverageStore {
    connection: Connection,
}

impl CoverageStore {
    pub fn open(engine_root: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(engine_root).map_err(|error| error.to_string())?;
        let connection = Connection::open(engine_root.join(COVERAGE_FILE_NAME)).map_err(text)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(text)?;
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE IF NOT EXISTS games (
                     archive_id INTEGER PRIMARY KEY,
                     system TEXT NOT NULL,
                     cover INTEGER NOT NULL,
                     screenshot INTEGER NOT NULL,
                     logo INTEGER NOT NULL,
                     banner INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS games_by_system ON games (system, archive_id);
                 CREATE TABLE IF NOT EXISTS generation (value INTEGER NOT NULL);
                 INSERT INTO generation SELECT 0
                     WHERE NOT EXISTS (SELECT 1 FROM generation);",
            )
            .map_err(text)?;
        Ok(Self { connection })
    }

    /// Writes a batch in one step and moves the generation on.
    pub fn record(&mut self, games: &[GameArt]) -> Result<(), String> {
        let transaction = self.connection.transaction().map_err(text)?;
        {
            let mut insert = transaction
                .prepare("INSERT OR REPLACE INTO games VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
                .map_err(text)?;
            for game in games {
                let [cover, screenshot, logo, banner] = game.states.map(|state| state as u8);
                insert
                    .execute(params![
                        game.archive_id,
                        game.system,
                        cover,
                        screenshot,
                        logo,
                        banner
                    ])
                    .map_err(text)?;
            }
        }
        transaction
            .execute("UPDATE generation SET value = value + 1", [])
            .map_err(text)?;
        transaction.commit().map_err(text)
    }

    /// Changes whenever anything was recorded: counts are read again then.
    pub fn generation(&self) -> Result<u64, String> {
        self.connection
            .query_row("SELECT value FROM generation", [], |row| {
                row.get::<_, i64>(0)
            })
            .optional()
            .map(|value| value.unwrap_or_default().max(0) as u64)
            .map_err(text)
    }

    pub fn counts(&self, system: Option<&str>) -> Result<CoverageCounts, String> {
        let mut columns = vec![
            "count(*)".to_string(),
            format!("total({NONE})"),
            format!("total({INCOMPLETE})"),
        ];
        for kind in ArtKind::ALL {
            let column = kind.column();
            for state in [3, 2, 1, 0] {
                columns.push(format!("total({column} = {state})"));
            }
        }
        let sql = format!(
            "SELECT {} FROM games WHERE ?1 IS NULL OR system = ?1",
            columns.join(", ")
        );
        self.connection
            .query_row(&sql, [system], |row| {
                // total() answers with a real number, also over no rows.
                let number = |index: usize| row.get::<_, f64>(index).map(|value| value as u64);
                let mut counts = CoverageCounts {
                    total: row.get::<_, i64>(0)?.max(0) as u64,
                    no_artwork: number(1)?,
                    incomplete: number(2)?,
                    ..CoverageCounts::default()
                };
                for (position, kind) in counts.kinds.iter_mut().enumerate() {
                    let first = 3 + position * 4;
                    *kind = KindCounts {
                        local: number(first)?,
                        to_download: number(first + 1)?,
                        placeholder: number(first + 2)?,
                        absent: number(first + 3)?,
                    };
                }
                Ok(counts)
            })
            .map_err(text)
    }

    /// One page of the games a filter selects, in id order, after `after`.
    pub fn matching_ids(
        &self,
        filter: &CoverageFilter,
        after: Option<i64>,
        limit: u32,
    ) -> Result<Vec<i64>, String> {
        let mut conditions = vec![
            "(?1 IS NULL OR system = ?1)".to_string(),
            "(?2 IS NULL OR archive_id > ?2)".to_string(),
        ];
        if filter.no_artwork {
            conditions.push(NONE.to_string());
        }
        if !filter.missing.is_empty() {
            let any: Vec<String> = filter
                .missing
                .iter()
                .map(|kind| format!("{} < {GENUINE}", kind.column()))
                .collect();
            conditions.push(format!("({})", any.join(" OR ")));
        }
        let sql = format!(
            "SELECT archive_id FROM games WHERE {} ORDER BY archive_id LIMIT ?3",
            conditions.join(" AND ")
        );
        let mut statement = self.connection.prepare(&sql).map_err(text)?;
        statement
            .query_map(params![filter.system, after, limit], |row| row.get(0))
            .map_err(text)?
            .collect::<Result<_, _>>()
            .map_err(text)
    }
}

fn text(error: rusqlite::Error) -> String {
    format!("the artwork counts could not be read or written: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ArtState::{Absent, Local, Placeholder, ToDownload};

    fn game(archive_id: i64, system: &str, states: [ArtState; 4]) -> GameArt {
        GameArt {
            archive_id,
            system: system.to_string(),
            states,
        }
    }

    #[test]
    fn coverage_is_counted_and_selected_without_listing_every_id() {
        let root = tempfile::tempdir().unwrap();
        let mut store = CoverageStore::open(root.path()).unwrap();
        assert_eq!(store.counts(None).unwrap(), CoverageCounts::default());
        store
            .record(&[
                game(1, "MegaDrive", [Local; 4]),
                game(2, "MegaDrive", [Placeholder, Absent, Absent, Absent]),
                game(3, "PSX", [ToDownload, Local, Absent, Absent]),
            ])
            .unwrap();
        assert_eq!(store.generation().unwrap(), 1);
        let all = store.counts(None).unwrap();
        assert_eq!((all.total, all.no_artwork, all.incomplete), (3, 1, 2));
        assert_eq!(
            all.kinds[0],
            KindCounts {
                local: 1,
                to_download: 1,
                placeholder: 1,
                absent: 0
            }
        );
        assert_eq!(store.counts(Some("PSX")).unwrap().total, 1);
        let missing_cover = CoverageFilter {
            missing: vec![ArtKind::Cover],
            ..CoverageFilter::default()
        };
        assert_eq!(store.matching_ids(&missing_cover, None, 10).unwrap(), [2]);
        let none = CoverageFilter {
            no_artwork: true,
            ..CoverageFilter::default()
        };
        assert_eq!(store.matching_ids(&none, None, 10).unwrap(), [2]);
        let every = CoverageFilter::default();
        assert_eq!(store.matching_ids(&every, None, 2).unwrap(), [1, 2]);
        assert_eq!(store.matching_ids(&every, Some(2), 2).unwrap(), [3]);
        // A picture arriving replaces the game's row.
        store.record(&[game(2, "MegaDrive", [Local; 4])]).unwrap();
        assert_eq!(store.counts(None).unwrap().no_artwork, 0);
        assert_eq!(store.generation().unwrap(), 2);
    }
}
