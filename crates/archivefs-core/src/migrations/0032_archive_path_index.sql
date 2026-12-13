-- Schema 32: an index on the path a file is stored at.
-- Renaming, undoing, recovering and repairing look a game up by that path;
-- without an index each lookup read the whole `archives` table (about 1,500
-- pages for 96,000 games), several times for every file. This adds only an
-- index: no table or column an older EmuWiz reads changes.
CREATE INDEX archives_absolute_path ON archives(absolute_path_cached);
