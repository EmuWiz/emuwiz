-- Schema 34: the names a game's catalogues give it when they disagree, and
-- what the person decided.
-- One row per game. `candidates_json` is every name with its catalogue and
-- the checksum it stands on, as the check saw them; `file_key` is the file
-- the check read (size, times, device, inode). `decision_json` is the
-- person's decision (use one name, keep the current name, decide later) with
-- the file and the names it was made on, so the same unchanged game with the
-- same names is not asked again. Nothing here is read by verification: a
-- decision never makes a game verified. This adds one table only: no table
-- or column an older EmuWiz reads changes.
CREATE TABLE dat_name_candidates (
    archive_id      INTEGER PRIMARY KEY,
    archive_path    BLOB NOT NULL,
    file_key        TEXT NOT NULL,
    candidates_json BLOB NOT NULL,
    noted_at        TEXT NOT NULL,
    decision_json   BLOB,
    decided_at      TEXT
) WITHOUT ROWID;
