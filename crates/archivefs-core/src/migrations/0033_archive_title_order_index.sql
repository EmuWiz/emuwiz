-- Schema 33: an index in the Library's own title order.
-- The Library's first cards, when no remembered page fits the library (a
-- first start, or a start after a scan or a rename made while EmuWiz was
-- closed), come from the first rows in title order. Without an index that
-- read every game's row and sorted them all: about a second and a half from
-- a cold disk for 150,000 games. This adds only an index: no table or column
-- an older EmuWiz reads changes.
CREATE INDEX archives_title_order ON archives(display_name COLLATE NOCASE, id);
