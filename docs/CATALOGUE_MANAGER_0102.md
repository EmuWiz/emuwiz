# Catalogue manager (0.10.2) - acceptance criteria

From an ordinary person's point of view, on the one Catalogues page (DAT Catalogues):

1. At a glance: counts of installed / up to date / outdated / missing / failed catalogues.
2. One "Check for updates" (first called "Update All") looks for a newer version of every
   catalogue EmuWiz may download, and installs it. A source that fails
   (for example Redump's Xbox BIOS link) shows a plain sentence with Retry and an Import
   alternative; every other source still updates; the installed copy is never touched by a failure.
3. One switch "Every week by itself" plus each source's own switch. Manual import stays.
4. "Import TOSEC pack (ZIP)" or "(folder)" in one step: only DAT files are unpacked, groups for the
   systems in the library are pre-ticked as "suggested for your library" (untick any), and staged.
   Activation stays explicit. No-Intro ZIP import is unchanged.
5. "Your systems": every system in the library is listed as installed and working / available to
   install / download failed / manual import only (with the provider link) / no suitable catalogue known.
   Recognising a platform alone is not support.
6. An unmatched game on Acorn Archimedes, MSX, MSX2, DOS, Macintosh, Oric, CD32 or CDTV reads "no match",
   not "Needs catalogue data", once a suitable catalogue is installed.

Never changed: revision history, rollback, verification protections, existing evidence, game files.
Limits: No-Intro and TOSEC only allow browser downloads (no scraping); a "newer pack may exist"
notice needs pack age, shown as a reminder to check the provider's page.

Optional libretro lists: "Add the libretro lists (optional)" on the Catalogues page lets a person
tick Redump systems and the Sharp X68000, read a preview (systems, sizes, licence CC-BY-SA-4.0 and
attribution) and confirm before anything is downloaded. Not part of Set up recommended, weekly or
Check for updates; shown as "via libretro (snapshot of Redump data, not Redump-verified)", never as
official Redump data. One of these lists, libretro's copy of the TOSEC list for Sharp X68000 disks,
is also added without a press when it fits the person's games, unless "Add compatible catalogues
automatically" is switched off.
See THIRD_PARTY_NOTICES.md. Hash fields come from libretro's snapshot and may lag Redump.
