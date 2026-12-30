//! The library entry a scan leaves at a file's original path when the file was
//! put there by hand and taken away again (#540). Undo needs that path back.
//! The entry is never deleted: it and the game exchange places, inside the
//! commit that moves the game, and the journal says so first.
use super::*;

/// The bound library entry is not listed as present, in plain words.
pub(super) fn not_present(entry: &TransactionEntry, reverse: bool, recovery: bool) -> String {
    let (path, what) = if reverse {
        (&entry.destination_path, "Undo")
    } else {
        (&entry.source_path, "this")
    };
    // An interrupted move may already have moved its file.
    let end = if recovery {
        "an earlier move was interrupted, so the file may already have moved"
    } else {
        "nothing was changed"
    };
    format!(
        "the library does not list {} as present. If the file is there now, scan its game folder, then try {what} again; {end}",
        path.display()
    )
}

/// The exchange recorded in an entry's journal before anything moves, so that
/// recovery and a roll-forward accept exactly that library entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Exchange {
    archive: i64,
    created_at: String,
}

pub(crate) const EXCHANGE_KEY: &str = "organisation_undo_exchange_v1";

pub(super) fn recorded(entry: &TransactionEntry) -> Option<Exchange> {
    serde_json::from_value(entry.unknown.get(EXCHANGE_KEY)?.clone()).ok()
}

/// Whether `id` at `at` is exactly the entry this Undo recorded, still missing.
/// Once the two have exchanged places (`done`), an entry a scan had listed is
/// not missing until the next scan.
/// Decided once, before anything moved; what was saved for it since does not
/// stop recovery from finishing what the journal says.
pub(super) fn is_recorded(
    c: &Connection,
    id: i64,
    entry: &TransactionEntry,
    at: &Association,
    done: bool,
) -> std::result::Result<Option<Exchange>, String> {
    let Some(known) = recorded(entry).filter(|known| known.archive == id) else {
        return Ok(None);
    };
    let same: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM archives WHERE id=?1 AND created_at=?2 AND source_folder_id=?3 AND relative_path=?4 AND (?5 OR last_verified_missing_at IS NOT NULL))",
            params![id, known.created_at, at.folder, at.relative, done],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    Ok(same.then_some(known))
}

fn kept_place(id: i64, path: &Path) -> String {
    Refusal::NameKept.say(format!(
        "catalogue absolute path collision: the library keeps a missing entry (id {id}) for {}",
        path.display()
    ))
}

/// Every place a missing library entry holds, with why a game cannot be moved
/// there. Read once for a preview.
pub(crate) fn missing_places(database: &Database) -> std::collections::HashMap<PathBuf, String> {
    let read = || -> rusqlite::Result<_> {
        database
            .connection
            .prepare("SELECT id,absolute_path_cached FROM archives WHERE last_verified_missing_at IS NOT NULL AND typeof(absolute_path_cached)='blob'")?
            .query_map([], |r| {
                let (id, path): (i64, Vec<u8>) = (r.get(0)?, r.get(1)?);
                let path = PathBuf::from(OsString::from_vec(path));
                let why = kept_place(id, &path);
                Ok((path, why))
            })?
            .collect()
    };
    // Unreadable: nothing is blocked early, and the move's own check decides.
    read().unwrap_or_default()
}

/// Why a move cannot take `at`: library entry `id` is there. One that is only
/// missing is kept, and the refusal says what it is.
pub(super) fn occupied(c: &Connection, id: i64, at: &Association) -> String {
    let missing = c
        .query_row(
            "SELECT last_verified_missing_at IS NOT NULL FROM archives WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap_or(false);
    let path = Path::new(OsStr::from_bytes(&at.absolute));
    if missing {
        kept_place(id, path)
    } else {
        Refusal::NameInLibrary.say(format!(
            "catalogue absolute path collision: entry {id} is at {}",
            path.display()
        ))
    }
}

/// Accepts library entry `id` at `at` as the leftover of this very move, or
/// says why not. It must be missing, first seen after the move emptied that
/// path, record the same size and time, contradict no stored hash, and carry
/// nothing but scan results: any row of any table that names it refuses,
/// whatever table that is. Whether the path is free on disk is still the
/// move's own check.
pub(super) fn find(
    c: &Connection,
    id: i64,
    entry: &TransactionEntry,
    at: &Association,
    game: i64,
) -> std::result::Result<Exchange, String> {
    judge(c, id, entry, at, game, false)
}

/// [`find`], for an entry that must be listed as present or must be missing.
fn judge(
    c: &Connection,
    id: i64,
    entry: &TransactionEntry,
    at: &Association,
    game: i64,
    present: bool,
) -> std::result::Result<Exchange, String> {
    let path = Path::new(OsStr::from_bytes(&at.absolute)).display();
    let e = |e: rusqlite::Error| e.to_string();
    struct Row {
        folder: i64,
        relative: Vec<u8>,
        missing: bool,
        size: Option<i64>,
        modified: Option<i64>,
        created_at: String,
        created: Option<i64>,
        hashes: bool,
    }
    let row = c
        .query_row(
            "SELECT b.source_folder_id,b.relative_path,b.last_verified_missing_at IS NOT NULL,\
             b.size_bytes,b.modified_time_unix_seconds,b.created_at,\
             CAST(strftime('%s',b.created_at) AS INTEGER),\
             (b.content_hash IS NULL OR a.content_hash IS NULL OR b.content_hash=a.content_hash)\
             AND (b.archive_hash IS NULL OR a.archive_hash IS NULL OR b.archive_hash=a.archive_hash)\
             FROM archives b, archives a WHERE b.id=?1 AND a.id=?2",
            params![id, game],
            |r| {
                Ok(Row {
                    folder: r.get(0)?,
                    relative: r.get(1)?,
                    missing: r.get(2)?,
                    size: r.get(3)?,
                    modified: r.get(4)?,
                    created_at: r.get(5)?,
                    created: r.get(6)?,
                    hashes: r.get(7)?,
                })
            },
        )
        .map_err(e)?;
    if row.folder != at.folder || row.relative != at.relative {
        return Err(Refusal::NameInLibrary.say("catalogue absolute path collision"));
    }
    if present == row.missing {
        return Err(format!(
            "the library also lists a game at {path}, where Undo would put this file back. If nothing is there now, scan that game folder, then Undo again"
        ));
    }
    let after = matches!((row.created, entry.applied_at_unix), (Some(created), Some(applied)) if u64::try_from(created).is_ok_and(|created| created >= applied));
    let why = if row.size != i64::try_from(entry.identity.size_bytes).ok()
        || row.modified != Some(entry.identity.modified_unix)
        || !row.hashes
    {
        Some("it describes a different file".to_string())
    } else if !after
        // Judged by an earlier run of this same Undo, whose roll-forward may
        // have moved the recorded time of the move.
        && recorded(entry)
            != Some(Exchange {
                archive: id,
                created_at: row.created_at.clone(),
            })
    {
        Some("it was in the library before this file was moved, so EmuWiz cannot tell that it is the same game".to_string())
    } else {
        saved_data(c, id)?.map(|table| {
            format!("it carries information saved for that entry ({table}), which Undo must not separate from it")
        })
    };
    match why {
        None => Ok(Exchange {
            archive: id,
            created_at: row.created_at,
        }),
        Some(why) => Err(format!(
            "the library still holds a missing entry (id {id}) for {path}, where Undo would put this file back, and {why}. EmuWiz leaves that entry as it is, so this Undo cannot run"
        )),
    }
}

/// An Undo was interrupted after its file went back and a scan ran before
/// recovery: the game's own entry `game` is missing at `from`, and the scan
/// listed the same file as a new entry at `to`. Inside the caller's
/// transaction the game is listed again, so the exchange can give it the place
/// its file is at. Only a scan may say that an entry is missing, so the new
/// entry keeps what that scan wrote, and the next scan finds nothing at the
/// place it takes. Every other rule of [`find`] applies to it; `None` when
/// this is not what happened.
pub(super) fn scanned_since(
    c: &Connection,
    entry: &TransactionEntry,
    game: i64,
    from: &Association,
    to: &Association,
) -> std::result::Result<Option<Exchange>, String> {
    let [id] = row_ids(c, "archives", "absolute_path_cached", &to.absolute)?[..] else {
        return Ok(None);
    };
    let listed: bool = c
        .query_row(
            "SELECT last_verified_missing_at IS NULL FROM archives WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if id == game || !listed {
        return Ok(None);
    }
    let found = c
        .execute(
            "UPDATE archives SET last_verified_missing_at=NULL WHERE id=?1 AND source_folder_id=?2 AND relative_path=?3 AND absolute_path_cached=?4 AND last_verified_missing_at IS NOT NULL",
            params![game, from.folder, from.relative, from.absolute],
        )
        .map_err(|e| e.to_string())?;
    if found != 1 {
        return Ok(None);
    }
    judge(c, id, entry, to, game, true).map(Some).map_err(|why| {
        format!("an Undo was interrupted and a scan then listed its file as another entry, which cannot be joined to the game: {why}")
    })
}

/// The first table holding anything about `id` that a scan did not write.
/// Read from the database's own schema, so a table added later counts too.
fn saved_data(c: &Connection, id: i64) -> std::result::Result<Option<String>, String> {
    let e = |e: rusqlite::Error| e.to_string();
    let tables: Vec<String> = c
        .prepare(
            "SELECT m.name FROM sqlite_master m WHERE m.type='table' AND EXISTS(\
             SELECT 1 FROM pragma_table_info(m.name) WHERE name='archive_id') ORDER BY m.name",
        )
        .map_err(e)?
        .query_map([], |r| r.get(0))
        .map_err(e)?
        .collect::<rusqlite::Result<_>>()
        .map_err(e)?;
    for table in tables {
        let held: bool = match table.as_str() {
            "archive_scan_observations" => false,
            // Every choice or answer from outside the scan counts as saved.
            "platform_assignments" => c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM platform_assignments WHERE archive_id=?1 AND source IN (?2,'romm','verified_dat'))",
                    params![id, MANUAL_PLATFORM_SOURCE],
                    |r| r.get(0),
                )
                .map_err(e)?,
            _ => c
                .query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM \"{table}\" WHERE archive_id=?1)"),
                    [id],
                    |r| r.get(0),
                )
                .map_err(e)?,
        };
        if held {
            return Ok(Some(table));
        }
    }
    Ok(None)
}

/// A relative path no file can have, for the moment between the two moves.
fn parked(id: i64) -> Vec<u8> {
    format!("\0emuwiz-undo-{id}").into_bytes()
}

/// Takes the leftover entry off `at`, inside the caller's transaction.
pub(super) fn step_aside(
    c: &Connection,
    exchange: &Exchange,
    at: &Association,
    present: bool,
) -> std::result::Result<(), String> {
    moved(
        c,
        "UPDATE archives SET relative_path=?1 WHERE id=?2 AND source_folder_id=?3 AND relative_path=?4 AND created_at=?5 AND (last_verified_missing_at IS NULL)=?6",
        params![
            parked(exchange.archive),
            exchange.archive,
            at.folder,
            at.relative,
            exchange.created_at,
            present
        ],
    )?;
    c.execute(
        "UPDATE scan_fingerprints SET relative_path=?1 WHERE source_folder_id=?2 AND relative_path=?3",
        params![parked(exchange.archive), at.folder, at.relative],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Puts it, otherwise untouched, where the game was.
pub(super) fn take_place(
    c: &Connection,
    exchange: &Exchange,
    was: &Association,
    now: &Association,
) -> std::result::Result<(), String> {
    let file = Path::new(OsStr::from_bytes(&now.absolute))
        .file_name()
        .ok_or("path has no file name")?;
    moved(
        c,
        "UPDATE archives SET source_folder_id=?1,relative_path=?2,absolute_path_cached=?3,file_name_cached=?4 WHERE id=?5 AND relative_path=?6",
        params![
            now.folder,
            now.relative,
            now.absolute,
            file.as_bytes(),
            exchange.archive,
            parked(exchange.archive)
        ],
    )?;
    c.execute(
        "UPDATE scan_fingerprints SET source_folder_id=?1,relative_path=?2 WHERE source_folder_id=?3 AND relative_path=?4",
        params![now.folder, now.relative, was.folder, parked(exchange.archive)],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn moved(
    c: &Connection,
    sql: &str,
    values: &[&dyn rusqlite::ToSql],
) -> std::result::Result<(), String> {
    match c.execute(sql, values).map_err(|e| e.to_string())? {
        1 => Ok(()),
        _ => Err("the leftover library entry changed during Undo".into()),
    }
}
