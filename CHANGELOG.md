# Changelog

All notable user-facing changes to EmuWiz are recorded here. The format is
loosely inspired by [Keep a Changelog](https://keepachangelog.com/), but this
project does not yet claim strict compliance with that format, and versions
prior to 1.0 do not follow semantic versioning guarantees.

Entries below `Unreleased` and each tagged version are reconstructed from git
tags, commit history, and `Cargo.toml` version bumps. Where a commit's exact
user-facing effect could not be confirmed from its message and diff alone,
this file describes only what the code and history actually show, rather than
guessing at intent, dates, or scope.

## v0.10.2 (unreleased)

Changes merged to `main` since v0.10.1. Linux-only and pre-1.0.

- **Library schema 33 on first upgrade.** If your library is still on schema 31
  or 32, EmuWiz offers the upgrade in the app (a notice above whatever page is
  open asks "Upgrade your library database?", with an "Upgrade library"
  button), makes and verifies a backup first, then upgrades without scanning
  any folder. Old
  upgrade backups are archived, never deleted: when the folder holds too many,
  the oldest are moved into an archive instead of blocking the upgrade.
- Home shows a clear upgrade notice with an "Upgrade library" button. Identify Games and
  Check My Games read more simply, the Arcade card's badge no longer wraps, and
  errors show a short plain-English summary with the details expandable.
- Bulk Rename checks permissions before it starts. If a folder or file cannot be
  changed, it says so in plain English, writes nothing, and says how to fix it.
- A new Backups panel lists the backups EmuWiz made, including archived ones,
  and restores one exactly as it was.
- Undo and History say what really happened: a rename that History already
  undid is no longer offered Undo again, an Undo that finished no longer says
  it needs attention, and the Undo wording matches the buttons you see.
- A game with several discs shows as one card with its discs in order, and discs
  group only within one release.
- Cheat Finder now covers the Spectrum 128K (it searches and changes every RAM
  bank), Commodore 64, Amstrad CPC, MSX and Atari 8-bit, and tells you which
  places can be changed and which can only be read.
- Play with cheats: switch cheats on and off while the game runs, use one-time
  cheats, and switch on saved cheats in a game started without any. The running
  game's cheat switches appear on Game Details and in the Cheats Centre. EmuWiz
  says when switching a cheat on ends hardcore achievements, and when a cheat's
  state is not known. Cheats work with the Flatpak RetroArch exactly as with the
  system one.
- New RetroArch and core builds are checked automatically for the Cheat Finder,
  and trainers, Explore and restorations use whichever RetroArch and core builds
  you have rather than two fixed ones.
- Museum Explore works with either RetroArch (system or Flatpak) and any build
  of the core.
- The catalogue manager has a "Check for updates" button (first called "Update
  All") that reports a result for each source, so one failing source does not
  stop the others, and a weekly update switch ("Every week by itself"). Each system shows its own catalogue state, and the older-computer
  expectations include NEC PC-8801 and Sharp X68000.
- A TOSEC pack can be imported in one step: only the DAT files are staged, and
  activating them stays your choice.
- Redump BIOS links are fixed.
- A Flatpak launch refusal now says Play is supported with or without cheats.

## v0.10.1 (unreleased)

Changes merged to `main` since the 0.10.0 test build (`918e05fe`). Linux-only and
pre-1.0.

- Bulk Rename takes the game's covers, screenshots, manuals, `assets/` pictures
  and its `gamelist.xml` entry along with it, and keeps `metadata.pegasus.txt`
  and playlist references in step. A picture or manual keeps its old name only
  when another file already uses the new name; the result says which ones and
  why. The Rename button now asks "Rename N files?" first, and the tick box at
  the top of the list selects every listed game on every page. A rename is one
  History entry, and one Undo puts the games, their pictures and manuals and the
  game lists back. If a rename or Undo is cut short before the pictures and
  lists have followed, starting EmuWiz or pressing Undo again finishes it.
- Renaming, Undo and the rename preview are faster on large libraries: a game
  is looked up through a stored-path index instead of reading the whole library,
  each folder is listed once per preview, each file is read once per operation,
  and consecutive small files share one journal write.
- **Library schema 32 (one new index, nothing else changes).** EmuWiz now asks
  before upgrading a library from 0.10.0: "Upgrade your library database?",
  with "Upgrade library" and "Not now". If you choose "Not now", the library
  stays visible and usable for browsing and an "Upgrade now" button stays
  available. If you upgrade, EmuWiz first makes and verifies one backup
  (`library.sqlite3.schema-31-before-32.backup`, beside the library), then adds
  the index. If the upgrade fails, the games still show, the failure is
  explained, and "Try the upgrade again" is offered; repeated failures keep one
  backup, not one per try. 0.10.0 can still read an upgraded library but will
  not write to it.
- Dreamcast VMU memory cards are found, and each save is shown with its
  picture.
- Save Centre suggests which game an unmatched save belongs to, from the save's
  own contents, with how sure it is and why. Nothing is assigned until you
  choose.
- The update check and all links point at the project's new home,
  `github.com/EmuWiz/emuwiz`, so the check works again after the move.
- Releases and installs now need the full security scan (all five CodeQL
  languages) to have passed on the exact commit, and any new serious finding
  beyond the recorded baseline stops a release. Ordinary changes are checked as
  before, and no extra approval step is added.

## v0.10.0 (unreleased)

Changes promoted to `main` since `v0.9.0`. Linux-only and pre-1.0.

- PlayStation 3 games that RPCS3 already has installed appear in the main
  Library, whoever installed them, and are started from their Game details;
  EmuWiz never moves, renames, checks or deletes anything in RPCS3's folders,
  and "Remove from EmuWiz" only stops showing the entry. **Library schema 31
  (two new tables, additive). Older EmuWiz versions cannot open the library
  after this update**: they refuse it and change nothing. Before the update
  changes anything it makes and verifies a backup of the library as it was
  (`library.sqlite3.schema-30-before-31.backup`, beside the library). Going
  back to an older version means restoring that backup with the installer's
  rollback; the updated library is kept aside, not deleted.

- Play history: EmuWiz's record of the games it started (when, on which emulator, how long, how it ended) is now
  yours to control. It stays on this computer, is on by default, and Settings has a switch to stop recording and a
  "Clear play history" button that asks first and says how many entries go. It is kept to the newest 1,000 entries.
  `emuwiz-cli play-history` lists it, and `clear --yes`, `off` and `on` do the same from the command line. Switching
  it off or clearing it never weakens save protection: the last session of each emulator, and any game still
  running, are kept for crash detection and recovery. While it is off or after clearing, the Save Continuity page
  and `continuity sessions` show those sessions by emulator and outcome only, without the game, unless the game is
  still running or its session needs attention.
- A library made by a newer EmuWiz can be opened read-only by this and later versions when the newer version
  records that older ones can still read it (its "minimum reader"); it is never migrated, downgraded or written, and
  every change is refused with a plain message. Versions installed before this one cannot do this and still refuse.
- Saturn disc patches can be applied from a game's Disc & ROM evidence: choose an IPS, BPS, UPS or PPF3 patch
  for the data track of a complete CUE set, say which disc number it was made for, check the Preview and
  confirm. EmuWiz copies the whole disc folder to a new `<folder>.patched` folder beside it and patches only
  the copy; the original disc is never changed. A disc that shares its folder with other games, a track file
  over 800 MiB, a set over 4 GiB or too little free space is refused with the reason. IPS and PPF patches
  carry no checksum of their source, and the Preview says so. SSP packages are not supported.
- A file inside a Dreamcast GDI can be replaced with a file of exactly the same length (Dreamcast panel),
  again as a new folder beside the original with Preview and confirmation. DCP packages are still not applied.
- Both list "Patched copies of this disc" with Undo, which moves a copy back out of the library and keeps it;
  a copy that was changed afterwards is never moved.
- POKE files (`.pok`) beside Amstrad CPC and Atari ST games are now read and listed under Classic trainers as
  unverified, preview-only candidates. They were reported as invalid before. Nothing is applied for them.
- Cheats card: after restoring a cheat backup, a problem reading the game's cheats is no longer hidden behind
  the "Restored" message.
- A loose disk game's private copy is never rebuilt by itself: a disk put beside the game after its copy
  was made is no longer taken in at launch (only the disk you start is). The game's Saves page lists such
  disks with why each is thought to be the game's: "verified" only when a DAT matches it and the game's disk
  to the same game (also when its name does not group, like `Trinity (Side C)`), otherwise "found beside the
  game by its name", which is not added. Adding shows what is copied, backs the copy up first, copies each
  disk as a new file and changes nothing already there; Undo takes back exactly what was added, and refuses
  once the game has saved onto it.
- Amstrad CPC disk games (`.dsk`) play from private copies in RetroArch's Caprice32 (cap32) core. What a
  game saves to its disks is kept with its private copy, for that game alone, and backed up with it; the
  original disks are never written to. Without this, Caprice32 keeps every game's disk changes by disk name
  in one folder, where games whose disks are named alike would take each other's saves. A game is not
  started with another core, or where RetroArch's settings could keep the copy's save folder for every
  game; it says why.
- Homebrew (Tools): browse the Homebrew Hub list and the built-in list by platform, kind and text, with
  descriptions, developers, pictures and release details; download NES, Game Boy, Game Boy Color and
  Game Boy Advance games, check them, add them to the library and play them.
  - Downloads a small selection of games checked against their developer's own site, from the developer's
    published releases. Every other game can be browsed and links to its official page.
  - The network is used only when asked. A game taken out of the library is kept, not deleted.
- A library scan now lists loose disc games of Sega Saturn, Sega CD and PC Engine CD (CUE sheets) and
  Dreamcast (GDI, and CUE that marks a GD-ROM's areas), not only PlayStation. A Dreamcast CUE is
  listed and can be checked but not played yet; when the same tracks are also a GDI, one of the
  two is the entry: the one already in the library, or else the GDI. The sheet is the game and its
  tracks are never separate games. A sheet with a missing, shared or unsafe track is reported and not listed. Checking against
  a catalogue covers the sheet and every track together. A track ISO that is already in the library
  keeps its entry.
- A game can be moved to another library folder, on the same drive or another one (All tools > Move a
  game between library folders).
  - A CUE, GDI or M3U moves with its whole set, several discs can move together, and progress RetroArch
    keeps beside the game goes with it. The game stays the same library entry; saved checks go with it
    when the moved file is proved byte-identical.
  - A move to another drive verifies every byte before the library is changed and keeps the original.
    Interrupted moves are finished or reversed when you choose Recover, and completed moves can be undone.
  - "Free up space" shows the kept originals with their sizes and permanently removes the ones you
    choose, after checking the moved game and the library again. Undo of those moves then ends.
  - Drives must be ext4 with no filesystem error on record.
- The installer and the upgrade preflight stop while a game move is unfinished.
- The Save Editor knows eleven more games: Super Mario 64, Mario Kart 64, Banjo-Kazooie, Ocarina of
  Time and Majora's Mask (Nintendo 64), Super Metroid and Chrono Trigger (SNES), The Minish Cap,
  Advance Wars, Golden Sun and Golden Sun: The Lost Age (Game Boy Advance). A search box finds a
  value by name, and the supported games are listed by system.
  Advance Wars is shown but not edited yet.
- The Save Editor changes a save only when it knows which release of the game wrote it.
  - It takes the release from your library, from a ROM you pick, or from your own choice. File names
    and library checks are not needed. A memory card names its own games.
  - European, US and Japanese releases that keep the same save are edited alike. A release
    whose own saves were not tested, but which is known to keep the same save, is marked so: an
    edited copy is the first choice, and replacing the save takes an extra tick. Any other release
    is shown or refused, with the reason.
  - A value whose edit was not seen in the game itself, or only in part, is labelled, and replacing
    a save with it changed takes the same tick.
  - Pokémon saves whose player name has accented letters or signs are recognised.
  - This also covers the games it already knew. If one of their saves is not recognised by itself,
    choose its release once.
  - "Back up unchanged" copies any save exactly as it is.
- Cheat Finder: Game Boy cheats can be found, changed, frozen, saved and reused, and exported to a
  RetroArch cheat file. Current limits:
  - Original Game Boy games using the Gambatte core. Game Boy Color games are not supported for
    searching or editing, and there is no mGBA editing support yet.
  - Single-byte writes at 0xC000-0xCFFF only, so some games' lives or health cannot be found or changed.
  - RetroArch export contains verified freeze cheats only, disabled by default.
- Cheat Finder: Mega Drive, Super Nintendo, PC Engine, Master System and Game Gear games can be
  searched, and cheats found, changed, frozen, saved, reused and exported to a RetroArch cheat file.
  Current limits:
  - The distribution's RetroArch 1.21.0 with Genesis Plus GX, PicoDrive, Snes9x, Beetle PCE or Beetle
    PCE Fast. Another version of RetroArch is refused; another version of the core is searched only.
  - Single bytes in the machine's work RAM, in plain cartridges whose header proves the machine. Other
    games (32X, CD, games with extra chips, SNES games with a save battery) are searched only or refused.
  - Only in the Cheat Finder's own session, with copied saves. Not in Flatpak RetroArch or ordinary play.
- Play can open a game inside a `.7z` (cartridge systems and ZX Spectrum tapes and snapshots) or a
  small zipped cue/bin disc, through native RetroArch and a private read-only Ratarmount mount.
- Save Manager (Saves): PS1 and PS2 memory-card saves and DuckStation/PCSX2 save states by game, with
  the library game each belongs to and how that is known, and verified backup and export. Originals
  are only read.
- When a launch is refused, the Launch page says why above its buttons, including Try once: what is
  missing, how to put it right when EmuWiz knows, and whether trying again is safe.
- Zipped C64 and MSX cartridges, and X68000 and PC-8801 floppy disk games (zipped, loose, or PC-8801
  in a `.7z`), play through RetroArch from a private copy kept in EmuWiz's data folder, so their saves
  last and the archive or original floppy image is never written.
  - Loose C64 cartridges (`.crt`) and loose C128 disk images (`.d64`, `.g64`, `.d71`, `.d81`) are played
    the same way. A loose C64 `.g64` disk is too, and both are handed to VICE itself as a private copy; those
    were tested without a real game. Loose C64 `.d64`, `.d71` and `.d81` disks are now offered too, through
    RetroArch and VICE itself; the folder they are in (`c64`, `Commodore 64`, …) says they are C64 disks,
    since the same files are used by the C128 and other Commodore machines.
    A loose X68000 hard-disk image (`.hdf`) is also played from a copy, though the Library does not list
    those yet. The disks of one game (`Disk 1`,
    `Side B`, `_s2`, and the like, in one folder) are all copied before it starts, and swapping uses those
    copies; a disk whose name does not say so clearly is a game of its own, and a disk you pick yourself
    in an emulator's own file window is not a copy. Tape images are played as they are: the emulators do
    not write to them. A loose MSX cartridge also plays in place, and its battery save is kept beside it.
  - A loose game EmuWiz renamed or moved, or whose rename was undone, keeps its private copy and saves.
    After a rename made elsewhere it starts a new copy; the earlier one, with its saves, is kept but
    not found by itself.
  - A game's Saves page can back its private copy up, restore a backup and undo that, showing the
    size first. All disks of a game go together: a restore that fails on one changes none, and a disk
    added after the backup is left as it is. It refuses while the game is open, and the progress a
    restore replaces is kept and backed up first.
  - Progress is also backed up by itself when a game ends and it has changed. Settings has whether that
    happens and how many automatic backups are kept (3, unless you choose otherwise; ones you make, and
    those an Undo has to do with, are never removed). None is made when nothing has changed, or when
    there is not enough free space, which the Saves page says. Backups are made and verified in EmuWiz's own data
    folder only; copying them to another drive or a network folder is turned off for now, because one
    that stopped answering could hold up other backups.
  - "Add blank save disk" on the Saves page of a C128 or C64 disk game (`.d64`, `.g64`, `.d71`) adds an
    empty formatted disk, named by you, to the game's private disks, for games that want one of their own.
  - The Launch page of a loose C64 or C128 disk game asks once whether it is typed on or played with a
    joystick (and, on a C128, which screen it uses), and remembers it for that game alone. Trinity (C128)
    is known and set up by itself. RetroArch's own settings and any file you made there are not changed.
  - Played with a joystick, which is how such a game starts until you choose otherwise, a controller's
    left stick now moves the joystick as well as its D-pad, in eight equally wide directions, and a
    stick resting slightly off-centre presses nothing. VICE otherwise used the stick as a mouse. This is
    set for that game only, and left out where RetroArch's options put paddles or a mouse on the port,
    or where RetroArch could keep it for every game. The joystick port (1 or 2) can be chosen per game.
    Tested with RetroArch's settings and the keyboard; a real controller has not been tried yet.
  - Change disks only when the game asks for one: while it is still saving, a change can spoil the save
    and put the rest of it on the next private disk. EmuWiz cannot see when a game has finished writing,
    and waiting a while does not prove it has. In Trinity, leave the save disk in until the game says
    "Insert Side 2 of the STORY disk". The Launch and Saves pages say so.
  - PC-8801 disk writes are turned on for that copy alone, through one RetroArch options file made
    for it (`config/QUASI88/<copy>.opt`). RetroArch needs a complete file there, so it starts as a
    copy of your PC-8801 options and is independent afterwards: later changes to your general options
    do not reach it. EmuWiz never changes a file that is already there.
- A zipped cue/bin Saturn disc can be prepared as a verified copy from its own page and played from
  it, including discs too large to play straight from the ZIP.
- Looking at a ZIP no longer reads all of it. On storage that cannot vouch for a file (remote or
  pooled folders), an unusual ZIP is read in full only when it is played, or for a Vita package when
  you press "Read the whole package".
- Unmounting with `fusermount3` or `fusermount` now passes `-u`; before, only `umount` worked.
- Check Games and DAT verification no longer keep results from another system's catalogue.
  - A result is saved only when the catalogue is for the game's system.
  - An unassigned MAME or FBNeo arcade catalogue counts only for arcade systems.
  - A game with no system gets one only from a single exact SHA-1 or SHA-256 match from a complete
    check, saved together with its result. If either cannot be saved, neither is kept.
  - MD5 still verifies games already on the catalogue's system.
  - Archive member names with apostrophes and other ordinary characters now verify.
  - A catalogue that fits none of a set's files no longer stops a whole `dat recheck` set run. Real
    read, database and integrity failures still stop it.
  - Eligibility and missing-catalogue advice name the formats a game's system needs and say when the
    catalogue checked does not list the game's format.
  - Single-game Rename of a loose file is prefilled from its verified catalogue name, when that name
    has the same file extension; archives keep their name.
  - A game on a system guessed by the scanner that matches another system's catalogue exactly is
    listed as a proposed correction, with its evidence. Nothing is changed until Platform
    Corrections has a preview and Undo.
  - Systems that are verified, read from the header or chosen by hand are listed for review and
    never changed.
  - Commodore CD32 and CDTV catalogue headers are recognised as those systems, not Amiga.
  - Save messages give the actual reason a result was not saved.
- New Blue page "Game recovery" (All Tools, Health & recovery; also a card on
  the game's own page) and `emuwiz-cli recovery`: for a game that cannot
  start, shows what is wrong with the evidence behind each finding, what
  would fix it, and what cannot be fixed. First supported case: an Amiga CD32
  disc stored as a ZIP (cue sheet, data track and WAV audio tracks), which no
  emulator opens. After a confirmation EmuWiz extracts the disc files as new
  files in its own prepared-media folder, checks each against the ZIP's
  checksum, reads them back and checks again; the game then starts from that
  copy through RetroArch's PUAE core. The ZIP is only read and never changed;
  nothing is downloaded; the copy can be removed again. The system is still
  known only from the folder, so the Launch page still asks for "Try anyway"
  or a remembered choice. Not supported and said so: ZIPs whose cue sheet
  does not match their files, `MODE2/2336` tracks, a bare ISO in a ZIP, 7z
  and RAR, CDTV, CHD, and every other system (see
  `docs/GAME_RECOVERY_ENGINE.md`). Several games can be prepared in one
  reviewed batch (one confirmation, one game at a time, can be cancelled and
  continued later, free space checked first), and the copies can be kept in
  another folder, for example on a larger disk. A prepared game keeps its
  copy and its remembered launch choice when it is renamed with Rename (and
  on Undo); a ZIP renamed or moved outside EmuWiz finds its copy again by a
  full content comparison, without extracting.
- Library files check (Problems & Repair) has a second part, "Where missing
  entries went", and there is a new `emuwiz-cli collection reconcile`. They
  explain what became of library entries whose file is not where the library
  last saw it: entries marked "file not found", entries that are not marked
  but have no file, and entries removed earlier by Forget Missing. Each entry
  gets an evidence level (confirmed move, strong match, metadata match, weak
  match, stale missing mark, possible match, unresolved) with the reasons,
  using EmuWiz's own rename history and the file system's record of each file
  rather than a checksum EmuWiz never stored. A matching name, size and date
  is reported as a metadata match, never as proof of the same contents. Links
  in the library folders are listed separately as working, broken, or
  pointing at storage that is not there. It only looks: no entry, mark, link
  or file is changed. Design: `docs/COLLECTION_RECONCILIATION.md`.
- New Blue page "PlayStation memory cards" (All Tools, Saves) and
  `emuwiz-cli memory-cards`: finds PS1 and PS2 memory cards in the save
  folders of PCSX2, DuckStation, RetroArch and RPCS3, and shows each save's
  title, game code, region and size. Cards are recognised by content: plain
  128 KB PS1 images (`.mcd`, `.mcr`, `.srm`), DexDrive `.gme`, VGS
  `.vgs`/`.mem`, PSP/PS3 `.vmp`, PS2 cards with and without ECC (PCSX2
  `.ps2`), and PCSX2 folder cards (listed only). A card can be backed up to a
  separate, verified copy. One save can be exported (`.mcs` for PS1, `.psu`
  for PS2), and a `.mcs`, PS1 `.psv` or `.psu` save can be added to a new
  copy of a card. A card that is opened is never changed: every result is a
  new file. Not supported and said so on the page: writing `.gme`, `.vgs` or
  signed `.vmp` cards, other single-save formats (`.psx`, `.mcb`, `.max`,
  `.cbs`, PS2 `.psv`), and anything but listing for folder cards. myMCpp and
  PSMemoryManager, if installed separately, can be started from the page;
  EmuWiz does not include them.
- PS2 save export on the PCSX2 page now writes standard `.psu` files that
  uLaunchELF, mymc and PCSX2's own tools read. Earlier releases wrote every
  file record first and then every file's contents, which only matched the
  standard for a save with a single file, so those exports could not be opened
  elsewhere and `.psu` files from other tools were refused. Restore now reads
  standard `.psu` files and still reads the older EmuWiz exports. A `.psu` with
  more than one file exported by this release cannot be restored by an older
  EmuWiz (it is refused, nothing is written).
- Scans now keep exact totals of skipped files for every reason, per scan and
  per source: unsupported format, unsupported variant, invalid content,
  ambiguous platform and recognised duplicates (identical copies of a
  catalogued ZIP). The totals no longer depend on the bounded sample of
  skipped files, so a scan skipping hundreds of thousands of files reports
  them exactly. `emuwiz-cli source scan`, the scan report, scan history and
  Attention all show these stored totals; recognised duplicates are never
  counted as unsupported formats. Scans made before this release show their
  breakdown as "not recorded". Library schema 30 (one new table, additive);
  the upgrade keeps a verified schema-29 backup.
- `emuwiz-cli dat recheck --unchecked` no longer waits for a choice when
  several trusted catalogues describe one system (TOSEC's Commodore 64 genre
  lists, say). Each game is read against every catalogue for its system that
  the check can use, and a result is saved only when they agree on one game:
  under each catalogue that verified it, with that catalogue's own id and
  bytes. Catalogues that disagree on the name, or a catalogue that lists the
  game more than once, save nothing and keep the reason. A catalogue that
  cannot be used for the system (another system's list, say) is left out and
  named; one that could be used but cannot be read now makes the system wait.
  A game that none of them lists is recorded once, with the file it read and
  the exact catalogue set, and is not read again until the file, its system
  or any catalogue in the set changes. Library schema 29 adds that record.

- Undo for mods, cheats and texture packs no longer takes its saved record's
  word for what it may touch. What ties a record, its destination folder and
  each file to an install is what EmuWiz itself kept in its backup store
  when it installed, not the record. A record is accepted only as the record
  of the one install it was written for, with all of that install's files:
  it cannot carry another install's files or leave its own out. A record
  that names a file or folder by anything but a plain path inside its
  destination folder is refused as a whole: nothing it names is read or
  changed. A file EmuWiz added is removed only if the backup store holds
  EmuWiz's receipt for that file under that folder. A replaced file is
  restored only from that install's own backup of it, and only while the
  file still holds what the install's receipt says was put there. An empty
  folder is removed only if it is on the way to a file Undo has just
  removed, or is the destination folder itself. Installs made before this
  version have no receipts: Undo no longer removes the files they added,
  and still restores the files they replaced. An older install that did both is refused as a whole; its files,
  its backups and its History entry are kept. Empty folders above the
  destination folder are left in place after Undo. Undo of an install is
  now refused, until it is looked at, while EmuWiz still holds a receipt for
  one of its files that the record says was not installed and something
  other than the original stands at that path: a file whose writing could
  not be confirmed, or, after an interrupted install, an original that was
  edited since or another file that has appeared there. Before, Undo went
  ahead around that file. There is not yet a way to clear this in the app.
  Limits: this does not protect against something able to change both
  EmuWiz's history folder and its backup folder. A rewritten record can
  still choose the permission bits of a restored file. For an install made
  before this version it can also leave some of that install's own files
  out of an Undo, and have that install's genuine original put back over a
  file it replaced that has changed since.
- Launching with RetroArch: EmuWiz now asks RetroArch for detailed output and
  keeps a bounded copy in memory (the first and last 64 KiB) to explain a
  launch that goes wrong. No RetroArch setting is changed. When a launch
  fails, the technical details show the last 40 lines only, with your home
  folder, your user name in paths, and the values next to a short list of
  labels (such as `password`, `token` and `api_key`) removed. The list is not
  complete: read the details before you share them.
  `EMUWIZ_RETROARCH_QUIET_LAUNCH=1` turns the detailed output off.
- Command line: `emuwiz-cli launch-history` lists, shows, deletes and clears
  the record EmuWiz keeps of launches that went wrong, and switches recording
  off or on. A record is kept for a failed launch and for a launch whose
  emulator said a save could not be written; it holds structured facts only
  (no emulator output, paths or addresses), at most 20 records for 14 days.
  Nothing writes to this history yet: Blue starts recording in a later
  change.
- Command line: `emuwiz-cli diagnose-launch` explains a failed emulator launch
  from what it left behind: how the process ended, what the emulator printed,
  its settings and a look at the files involved. It reports what happened
  separately from why, names the evidence behind every conclusion, lists what
  was not observed, and leaves a failure unexplained when the evidence does not
  explain it. What happened to the launch is stated apart from the verdict, and
  what you type about the launch (how it ended, its environment) is taken as
  supplied: it can suggest a cause, never establish one. Read-only: it starts
  nothing and changes nothing. RetroArch is the
  only emulator with log and settings support so far; for others it covers the
  process exit, missing libraries and sandbox refusals. Not yet in Blue.
- Check Games: a "Saved results that need checking again" card lists saved
  catalogue results that no longer count (and why), and can check those games
  again with progress and Stop. Finished sets stay saved; Continue checks the
  rest. Results that cannot be checked now are listed with the reason.
- Verifying games is faster: the CRC-32 step no longer limits hashing speed.
- DAT verification: `emuwiz-cli dat recheck` lists saved DAT results that are
  no longer backed by current evidence (saved before proof was recorded, file
  changed, catalogue changed) and, with `--confirm`, checks those games again
  by reading them. Work is saved one bounded set at a time, so stopping,
  a crash or a restart keeps every finished set and the next run continues
  with the rest. A saved result is never upgraded without reading the game
  again; the result it replaces is kept for the record. A verified file
  matches its catalogue entry; that says nothing about emulator compatibility.
- Database: library schema 27 adds two tables (replaced DAT evidence, and why
  a re-check saved nothing). Existing rows are not changed. A library that
  another build took to a different "schema 27" is now refused instead of
  opened.
- Favourites and collections in Browse & Play: a star on every game, user
  collections you can create, rename and delete, and a scope above the shelf
  (All games, Favourites, a collection) with its own sort. Library schema 28
  adds two tables for them and changes no existing row; it needs the explicit
  upgrade, and builds for schema 27 refuse an upgraded library. Loading the
  library saves an item automatically only when EmuWiz's own finished rename
  record proves where the game went; a saved game whose catalogue entry is
  gone is otherwise only offered a possible match by folder, file name and
  size, saved when you confirm it. See `docs/FAVOURITES_AND_COLLECTIONS.md`.
- Database recovery: `emuwiz-cli database-recover-journal` handles a library
  that EmuWiz refuses to open after a write was cut off. It copies the
  database and its journal, lets SQLite recover the copy, checks it and
  reports, without changing the library. `--apply <folder> --confirm` then
  lets SQLite recover the library itself, only if it is still exactly what was
  checked. The refusal to open such a library is unchanged.
- Discovery import Undo: refreshing disc order after a DAT verification no
  longer rewrites unchanged records, which used to mark every import in the
  library as modified and refuse its Undo.
- Games & collection: an explicitly labelled alternative way to play
  RollerCoaster Tycoon 2 with an OpenRCT2 you already installed and your own
  game folder. Readiness comes from the existing alternative-provider planner;
  the launch re-checks the executable and folder at click time. Nothing is
  installed, downloaded, copied or modified. OpenRCT2 is a separate GPL-3.0
  project; EmuWiz only starts it.
- Big Picture: a full-screen, controller-friendly game browser with large
  covers, D-pad and analogue-stick navigation, search with an on-screen
  keyboard, and system filtering, opened from the Library or with
  `--big-picture`. Keyboard and mouse work too. Play opens the existing Launch
  page, so every launch check is unchanged, and controller input is ignored
  while an emulator runs. Linux evdev controllers only.

### Interface: GUI v2 and EmuWiz Blue

- **GUI v2 is now the release `emuwiz` interface.** Native v2 pages replace
  the earlier ones for Problems & Repair, Playing Library, Launch and
  emulator setup, Sources, DAT, Cheats & Mods, Organisation, Saves and
  first-run onboarding.
- **EmuWiz Blue is the default view**, with an eight-row sidebar, an All
  Tools browser, Blue colour tokens, a visible focus ring, shared interface
  scale and status colours that follow the Blue profile. Settings keeps a
  "Use the Classic view" switch for the previous layout while the move to
  Blue finishes; it changes how EmuWiz looks, not what it does.
- Blue has native Home, Library, Browse & Play (master/detail), Game
  Details, Setup & Doctor, Manage, Needs Attention, Mounts, Media Sets,
  Library View History, Platform aliases, Database status and Providers
  pages, plus embedded Repair Review/History, Library Views, frontend
  export profiles, Collection Discovery, Save Vault and Converter actions.
- **"Why can't I play this?"** launch diagnosis, a per-game launch
  readiness summary and a Review Identity page explain why a game is not
  ready or did not verify automatically, and give a next step. Mr Wiz
  guidance now comes from one deterministic, scripted guidance engine.
- Long-running work uses shared job progress with phases and cooperative
  cancellation; History and Undo outcomes, refusal reasons and uncertain
  results are reported explicitly instead of as success.
- Large libraries: browsing is bounded and artwork decoding is deferred.
  Cold rendering of very large libraries can still exceed a frame budget.

### Library, catalogue health and identification

- **Every format the platform registry advertises is now stored by the
  Library scan.** `.pce`/`.sgx`, `.3ds`/`.cia`/`.cci`/`.cxi`, `.cso`,
  `.xci`/`.nsp`/`.nca`, `.32x`, `.col`, `.vec`, `.int`/`.itv`, `.neo`, `.dsi`,
  `.ndd`, `.68k`, `.d88x`, `.fdi`/`.thd`, `.jfd`, `.mfm`, `.vpk`, `.dms` and
  Amiga `.adz` were advertised as platform evidence but reported as
  "unsupported" and left out of the Library; they are stored on the same terms
  as `.gba` (platform from folder/signature/extension evidence, identity from a
  catalogue). The generated `docs/PLATFORM_FORMAT_COVERAGE_MATRIX.md` and
  `emuwiz-cli platform-coverage` list every platform × extension disposition;
  `.gdi`, `.ecm`, `.wad`, `.n-gage` and `.d81ns` stay deferred with reasons.
  The next scan re-inspects only files carrying a newly stored extension and
  archives whose listing had found no recognised member; every other
  fingerprint stays valid, so the scan does not start cold. Expect those files
  to appear as needing a platform confirmation unless their folder names one.
- **Valid media is stored with the platform its bytes prove, whatever folder
  it sits in.** An AmigaDOS FFS floppy (`DOS\1`), a Sinclair `.sna`/`.z80`
  snapshot the scanner had already validated, a Game Boy / Game Boy Color
  cartridge with a correct header, and a Super Magic Drive `.smd` dump were
  all stored with no platform in an unsorted folder; the scan now reads the
  same bounded structure the inspectors already read and records the machine
  (Game Boy / Game Boy Color cartridges keep the scan's existing header rule
  and `header_identity` provenance). A loose `.bin` with a Mega Drive cartridge header is
  discovered as a cartridge instead of "a .bin with no .cue sheet". Shared
  tape containers (`.tap`, `.tzx`) stay ambiguous on purpose. The generated
  coverage matrix now carries a "Validated content samples" table produced by
  scanning legally generated media through the real pipeline. Measured on a
  6,365-file Spectrum sample and the real Amiga folder: files in a folder that
  names their platform are read exactly as before; in a folder that does not,
  the extra structural reads are served from a small per-thread memo so a
  snapshot is parsed once per scan rather than once per consumer.
- **Shared signatures no longer confirm a platform on their own.** The
  registry marks `SEGA` at 0x100 (Mega Drive and 32X), `PLAYSTATION` in a
  disc's volume descriptor (PS1 and PS2), `TMR SEGA` (Master System and Game
  Gear), `ZXTape!` (Spectrum and CPC) and the Pokémon Mini header as
  *corroborated*, but the detector treated every signature as decisive, so a
  32X cartridge in an unsorted folder was confirmed as a Mega Drive. The
  detector now honours that marking; bounded checks read the cartridge
  console name (Mega Drive versus 32X), SYSTEM.CNF's `BOOT=`/`BOOT2=` line
  (PS1 versus PS2, for cooked and raw images), the `TMR SEGA` region nibble
  (Master System versus Game Gear) and the `SEGADISCSYSTEM` boot sector
  (Sega CD); decisive evidence outranks a shared signature, and where nothing
  can tell the machines apart the file is reported as ambiguous rather than
  guessed. A folder name still wins over a contradicting header, but only as
  probable. Rows the detector settled on such a signature are looked at again
  on the next scan; manual, catalogue-verified, RomM and folder assignments
  are untouched. (The owner's library had no such rows: every row in these
  families was assigned from its folder name.) A completed re-inspection
  that can no longer tell the machine retires the detector's earlier label
  (the history row is kept and the game reads as Unknown until a person or a
  catalogue decides); an inspection the detector reports as incomplete - an
  I/O error, a read that stopped short, a file that changed while open -
  never retracts anything: the row keeps its platform, is marked for retry,
  is listed in the scan summary and is re-inspected next time. While that
  mark stands the saved evidence is history, not current proof: the Library
  no longer shows the game's saved identity report as Verified (it reads
  "Rescan needed", the report itself is kept, and an exact DAT match recorded
  by an audit is unaffected), the catalogue health count treats the row as
  present but not verified, launch planning resolves no identity from it, and
  the Launch page and Gamer View say "Rescan to finish checking" with the
  Sources scan as the way back - the file is never called damaged. An
  incomplete inspection also never overwrites the saved report with the
  failed pass's result. A completed rescan clears the mark and restores
  Verified and Play from the same retained evidence. Manual, verified-DAT
  and RomM platform assignments keep their own authority. Deliberately conservative: while the mark stands, a
  freshly gathered selected-game report is also not relied on and the content
  path is withheld until a rescan completes, even for such assignments. Known limits:
  those detector-assigned rows are re-inspected on every rescan (bounded
  reads only); a file whose extension is not re-inspected (a `.gb`, say)
  is served from its size/mtime fingerprint without being opened, so a scan
  cannot notice that such a file has become unreadable; a `.md`/`.bin`/`.gen`
  whose header cannot be read is treated as not a cartridge rather than as
  an incomplete inspection; a
  32X-CD disc still reads as Sega CD; a `SEGA` header with an undocumented console name is
  family evidence only and stays unassigned until a folder or a person
  decides; a 32X cartridge whose header says `SEGA GENESIS` (they exist) is
  still confirmed as a Mega Drive when named `.bin`/`.md` outside a 32X
  folder (named `.32x` it asks instead).
- **A ScummVM "unknown game variant" guess no longer swallows a folder.**
  ScummVM's fallback detection claims any folder holding a lone `.cas`,
  `.bin`, `.dat` or `.z5` file; the scanner used to store such a folder as one
  ScummVM game and drop every other game inside it without a trace. Such
  folders are no longer stored as ScummVM games; files inside them with a
  recognised extension are catalogued on their own, and the scan summary names
  the folders. A genuine unknown-variant game (for example a lone Z-code story
  ScummVM's Frotz would run) is therefore no longer catalogued by the scan;
  a previously stored row for one is marked missing, not deleted. Media inside
  a confirmed ScummVM folder is listed in the scan summary.
- `.xex` files are told apart by their bytes: `XEX2` is routed to the Xbox 360
  identity check, an Atari 8-bit `$FFFF` binary-load file is validated as such,
  and other bytes are refused naming both platforms.
- **Catalogue health** records per-source scan coverage and source
  enablement, withholds "Missing" under unproven nested filesystem
  boundaries, and offers a reviewed source rebind on the Sources page.
- **Missing games review** previews and forgets confirmed-missing
  catalogue entries, with a receipt-based Undo (also in the CLI).
- **Library files check** is a read-only catalogue/library reconciliation
  that lists set-aside support files with reasons and can check a single
  file's content against a DAT on request.
- **Source roles** can be set per source and route scanning to the right
  subsystems. Scans of large nested sources are recoverable, and the
  silent per-source entry cap was removed.
- **Bounded Discovery preview and import** (Sources -> Discovery) can
  preview one folder, apply a reviewed allowlist without rescanning roots,
  and undo the import, covering ZX Spectrum media, Amiga ADF/ADZ/HDF/HDFX
  and LHA packages. `.lha`/`.lzh` and Wii U `.wud`/`.wux` are now catalogued
  media, and PC-8800, CPC and Sega 32X folder aliases were added.
- Loose PS1 CUE/BIN discs appear as one entry with whole-disc DAT
  verification. Multi-disc grouping handles more real-world layouts, and
  DAT-verified disc order is saved and used for launch.
- Game Details shows bounded read-only contents of Amiga RDB, HDF, HDFX and
  ADF images and NKit header inspection for GameCube/Wii images.
- ZX Spectrum PZX, NEX, UDI and MDR media receive bounded structural
  inspection. RZX recordings can be preserved with a content fingerprint;
  they are never offered as games for Play, DAT verification or frontend export.

### DAT management and verification

- **Managed DAT lifecycle:** browser-assisted No-Intro and TOSEC updates,
  expanded Redump coverage, custom DAT snapshots with explicit trust,
  registered remote custom DAT sources, No-Intro candidate comparison,
  streaming ingestion of large clrmamepro DATs, and DAT authority and
  freshness shown in the GUI.
- **DAT Duel** compares two catalogues read-only, from the CLI
  (`dat duel`) and from DAT Sources.
- Exact ZIP/7z and RAR member matches now count for the parent library row,
  and a saved exact DAT match marks a game as verified.
- A "no match" counts only against the item's own platform's DAT;
  unexamined archive content and size-only freshness never produce a DAT
  verdict, and strong-hash contradictions are preserved.
- Blue has scoped DAT verification, DAT health with Check All and DAT
  provenance in identity details. TOSEC coverage expectations were added
  for classic computers, and WHDLoad slave DAT evidence is reconciled in
  discovery.

### Organisation, rename, Undo and recovery

- **Sealed Undo journals:** rename-style Undo journals are sealed in a
  separate owner-only `undo-seals.sqlite3` beside the library database and
  verified before Undo, including after a restart. Older builds and legacy
  records remain safe.
- Rename apply syncs parent directories before recording completion,
  refuses a source swapped after preflight, and reports unresolved entries
  instead of completion.
- Journal reads refuse FIFOs and other non-regular files without blocking.
  Undo journal removal and Advanced Protection enrollment, reopening and
  checkpoints enforce the mixed-version writer guard before changing state.
- The quick verified rename workflow was restored. An optional,
  default-off **Advanced Protection** rename (signed recovery for one to
  eight regular files) exists for operators through Blue and the
  `emuwiz-r2` tool; it requires an owner-provisioned private ext4 root and
  never protects other renames automatically.
- **Duplicates** can be repaired with history and Undo, including "same
  game, different format" (CUE/BIN versus CHD, N64 byte order) through
  quarantine.
- **Frontend export:** publisher profiles create RomM or ES-DE link trees
  with preview, conflict checks, explicit apply and rollback. ES-DE
  `gamelist.xml` publication preserves existing entries, and the RetroDECK
  Playing Library projection is durable with recovery.
- Setup can be exported and an import previewed locally; a read-only
  pending recovery inspector was added, and History explains resume
  authority.

### Launch and emulator support

- Blue's cartridge launch now carries the verified platform and selected
  RetroArch core through to Play. Isolated fake-RetroArch acceptance covered
  SNES, NES, GBA and Mega Drive; ambiguous executables are refused explicitly.
- Native, AppImage and Flatpak installs are first-class launch targets for
  PCSX2, DuckStation, PPSSPP and melonDS, with narrow read-only Flatpak
  content visibility. An Auto / Preferred / Forced profile resolver drives
  DuckStation and PPSSPP and shows fallback and refusal.
- **Multi-disc launch:** verified disc sets are handed to DuckStation, or
  to a RetroArch core whose own `.info` lists m3u, as an ordered playlist.
- **Stop RetroArch:** a confirmed Stop asks the native RetroArch that EmuWiz
  started to close normally, with one request and no forced quit. It is
  refused for AppImage and any launch whose running program cannot be shown
  to be RetroArch itself, and never reaches other RetroArch sessions.
  **Flatpak RetroArch Stop is not supported yet:** EmuWiz does not launch
  Flatpak RetroArch, including through a `flatpak run` launcher script.
- New launch adapters for Atari800, Caprice32 and shadPS4 (extracted PS4
  folders); readiness previews only for b-em, NP2kai and Oricutron. Flycast
  GDI launch and ScummVM extracted-folder discovery and launch were added.
- Readiness ("Doctor") details now cover Azahar, Cemu, melonDS, mGBA,
  DeSmuME, Mesen, RMG, SameBoy, Hatari, Vita3K, VICE, openMSX, Snes9x,
  Stella, MAME, FBNeo, ScummVM and DOSBox Staging.
- Explicit BIOS setup with verify and Undo, a BIOS projection planner with
  rollback, FDS BIOS readiness, and per-game firmware guidance.
- Emulator lifecycle inventory, update availability, staged update review
  with rollback, and managed AppImage installs were added (applying updates
  is in the Classic interface; Blue shows read-only cards).
- Read-only guidance for Dolphin per-game profiles and save-state
  compatibility, plus Wii U key-store diagnostics and content readiness
  through the Cemu preflight.
- **Cemu launch** for extracted, already-decrypted Wii U base games, using
  the native default Cemu profile. Launch rechecks the exact content,
  profile and executable; it relies on title metadata and an executable
  format check, not hash or DAT verification, and does not launch WUD/WUX
  images or installed titles.

### Cheats, trainers and mods

- **Native cheat adapters** for DuckStation, PPSSPP (CWCheat), mGBA, MAME,
  melonDS, Flycast, Azahar, RPCS3, VICE, Mednafen and FBNeo, plus Action
  Replay, N64 GameShark, Game Boy Game Genie and classic POKE decoding.
  Cheats are routed by the selected emulator with plain-English
  applicability status.
- **Guarded cheat installs from Blue** with History and Undo for mGBA,
  Flycast, melonDS 1.1, DuckStation and PPSSPP (a new disabled CWCheat
  file for the pinned 1.19.3 AppImage only), plus RPCS3 `patch.yml`
  activation.
- **Launch-time cheats** can be chosen from the Playing Library for
  RetroArch (checked against the probed core), MAME and melonDS, and
  passed to VICE. MAME cheats are launch-time only, never installed.
- **Trainers:** WHDLoad trainer options are discovered from the game's
  slave and edited with Preview/Save/Undo (they are not yet used at launch;
  see Known limitations). ScummVM trainer Apply has History and Undo, and a
  saved trainer profile can be chosen for a Playing Library launch, which
  runs on a private settings copy without rewriting the profile,
  `scummvm.ini` or saves. No trainer effect is claimed.
- **Standalone patches:** IPS, BPS, UPS, xdelta and PPF patches apply to
  verified outputs with durable recovery; HackHash snapshots match patched
  ROMs and allow transactional patch apply.
- **Mod packages:** archived packages are inspected and matched to games,
  conflicts and cross-mod activation are previewed, and receipts share one
  durable history. PCSX2 textures, Cemu graphic packs, RPCS3 mod layering
  and PPSSPP textures are supported; RetroArch bezels have a safe apply.

### MAME and arcade

- Per-set compatibility for the installed MAME and FBNeo, with an emulator
  recommendation and static input requirements. Extracted set directories
  are ingested as logical media, and RetroArch launch is blocked for them.
- **Split rebuild, merged reconstruction and internal repair** are
  previewed and applied with Undo, including reviewed replacement of an
  existing parent ZIP and an explicit Finalise Replacement step.
- MAME Collection Health and local `-listxml` import with folder
  verification; NO_DUMP gaps are reported as known gaps, not blockers.
  Verified Playing Library machines launch natively in MAME.

### Saves

- **PS2 Save Vault:** memory card inventory and inspection, export of files
  and PSU saves, and guarded restore with journal recovery and Undo,
  embedded in Blue.
- Save-state inventory (with a read-only CLI), single-file and whole-tree
  save restore with Undo, and a save migration compatibility planner.

### Storage and conversion

- Storage review ("Where is my space going?") hands off to the Converter
  and Duplicates.
- CHD conversion, 7z/RAR extraction, archive pack/unpack, verified ZIP,
  PSP reversible shrink and Wii U WUD<->WUX conversion run through a
  durable conversion queue that recovers after restart.

### Metadata, artwork and manuals

- Optional ScreenScraper enrichment, multi-provider artwork aggregation and
  a native read-only RomM browser; a local Docker RomM is used for the
  session when the configured host is unreachable. RomM, ScreenScraper and
  Hasheous requests never use an environment proxy.
- Manuals: local and RomM manual association, a PDF page index, and
  in-process CBZ, CBR and isolated PDF viewing.

### Installer, release and packaging

- Release archives use the canonical name
  `emuwiz-<version>-linux-<arch>.tar.xz` with a `.sha256` sidecar, and
  always include `SBOM/` with the third-party licence texts and the bundled
  fonts' licences (OFL, Ubuntu Font Licence). Texts a published crate does
  not carry are taken verbatim from its upstream repository at the crate's
  recorded commit. Detached signing is optional.
- `install.sh` verifies every `SHA256SUMS` record before changing anything,
  refuses unchecked trees unless `--developer-unchecked-install` is given,
  refuses to upgrade a running EmuWiz, and writes the starter config with
  no-clobber linking.
- Upgrades keep each replaced binary under
  `$XDG_DATA_HOME/emuwiz-installer/previous/`, journal the upgrade, print
  exact restore steps after an interruption, and report kept versions and
  their disk use. Kept copies are never deleted automatically.
- README download steps now name the asset actually published for `v0.9.0`
  (`archivefs-v0.9.0-x86_64-linux.tar.gz`); later releases use the
  canonical name. Blue Settings has an explicit, read-only update check.

### Database

- The catalogue schema is now **26** (`v0.9.0` used 16). New steps add
  source roles, mod catalogue records, ScreenScraper metadata, catalogue-
  wide media topology evidence, MAME member evidence, scan coverage,
  source enablement, Discovery import history and DAT inventory digests.
- Pre-upgrade backups are bound to ownership receipts, check free space and
  have a retention cap; unsafe journal/WAL states block migration.
- A database from v0.9.0 is upgraded explicitly, never on an ordinary open:
  in the app via Database status -> Scan and upgrade library, or headless
  with `emuwiz-cli library-upgrade --confirm` (without `--confirm` it only
  reports). Both take a verified backup first. `library-scan` refuses an
  outdated database instead of upgrading it, and `library-status` now says
  so.

### Fixes

- Catalogue identity is preserved across rescans, and catalogue path
  overrides fail closed.
- BPS/UPS decoding, IPS output bytes and PSU entry tables were corrected;
  CUE handling honours pregap and INDEX boundaries.
- CHD Undo no longer quarantines or claims originals without proof, and
  damaged CHD hunks return errors instead of panicking.
- RetroArch cheat autoload destinations were corrected, and a failed
  hand-off is reported as a failure. KDE's Dolphin file manager is no
  longer mistaken for the emulator; multiple RPCS3 AppImages are offered
  as a choice.
- Security dependency updates: rustls 0.23.45 (RUSTSEC-2026-0285) and a
  vendored chd 0.3.4 (RUSTSEC-2026-0344).

### Known limitations

- Some workflows still open only in the separate specialist (Classic)
  interface, including emulator updates and Undo, CheatBase, ScreenScraper
  batch enrichment and library-wide Ready to Play. Blue save restore covers
  PS2 only; other save types are read-only.
- RetroArch Stop covers verified native launches only. Flatpak RetroArch Stop
  is not supported, and an AppImage launch has no Stop, so close RetroArch
  from its own window.
- Saturn CUE-tree and GDI patch apply exist in core but are not reachable
  from the GUI; Dreamcast DCP Apply stays refused until trustworthy package
  binding exists.
- A launch with saved WHDLoad trainer options is refused: plain FS-UAE has
  no verified way to receive them and Amiberry's channel is unverified.
  Direct ADF/HDF launch through FS-UAE or Amiberry is not wired.
- MAME cheat Apply is not implemented; homebrew providers have no GUI
  caller; NKit restore and IPF images are not supported.
- Discovery has no dry-run database diff, per-system scan filter or
  running-scan cancellation; Library Views rebuild their plan at Apply.
  Advanced Protection rename is default-off and limited to provisioned
  local ext4 roots.
- About 43 core-produced strings still contain arrow or check glyphs that
  the default fonts draw as empty boxes.
- Read-only commands register in a private per-user runtime directory without
  creating the Undo seal store. If that directory is unavailable, a concurrent
  EmuWiz fails closed for organising, renaming and Undo until the command exits.
  Separate profiles can still cause false older-writer refusals; see
  `docs/safety/undo-seal-store-startup-writes.md`.
- Downgrading libraries containing RZX recordings is unsupported. Earlier
  schema-26 builds stop before scanning writes, and published v0.9.0 refuses
  the newer schema; upgrade again to continue. See the
  [Spectrum downgrade policy](docs/ZX_SPECTRUM_SUPPORT.md#downgrade-policy).
- `affs-read` (Amiga file system reader) declares MIT in its Cargo.toml and
  README but publishes no licence file or copyright notice upstream. The
  release ships the standard MIT text labelled as that declared licence and
  records the missing upstream notice; no copyright holder or year is added.

## v0.9.0 (2026-09-13)

EmuWiz's first unified 0.9 workflow release. Linux-only and pre-1.0.

### Added

- **Unified Evidence Resolution** reconciles identity, authority, topology,
  readiness, and launch evidence with explicit explanations, conflicts, and
  fail-closed action safety.
- **DAT Authority and Collection Completeness** shows per-platform authority,
  expected/matched/missing/ambiguous counts, and read-only preparation and
  refresh impact.
- **Needs Attention and recovery** provides one issue-review entry point for
  identity, DAT, BIOS, topology, repair, publication, and recovery states.
- **Media Sets and MediaSwapPlan inspection** presents optical, floppy, and
  tape members, completeness, ambiguity, competing candidates, and declarative
  swap plans without executing swaps.
- **Topology-aware launch planning** projects proven start media and media
  requirements into existing launch readiness while keeping BIOS/profile
  blockers separate.
- **First-run novice journey and navigation coherence** guide users through
  Scan -> Understand -> Fix -> Organise -> Play with read-only explanations
  and clearer Sources, Library, and issue handoffs.

### Safety and performance

- Existing repair, organisation, recovery, and launch boundaries remain
  explicit, reviewable, and fail-closed; viewing and planning do not mutate
  source media or catalogue truth.
- Indexed DAT dashboard reads measured 638-799 ms on a 100k-record fixture
  (median 746 ms), with cached GUI rendering measured at 117 ms.

### Known limitations

- Automatic emulator media swapping is not implemented.
- Persisted topology evidence is not available catalogue-wide.
- Literal interactive GUI click automation is unavailable in the validation
  environment.
- The repository retains 9 known baseline test failures and 2 known baseline
  clippy warnings documented in release validation.
- Publisher/front-end profiles and other post-0.9 work remain deferred.

## v0.8.3 (2026-09-12)

Identity, launch, optical, and whole-collection library release
("Alpha 2.1"). Published at
[`v0.8.3`](https://github.com/kiehntre/emuwiz/releases/tag/v0.8.3).
The canonical Linux bundle and adjacent `.sha256` sidecar are published on
that release page.

### Added

- **Dolphin texture-mod inspection and apply workflow.** Selected PNG
  textures and validated manifest-backed texture packs can be previewed and
  applied through the GUI's verified transaction path, with backups and
  rollback. General mod formats remain outside this supported slice.

- **Verified disc and folder identity for more platforms.** ScummVM game
  folders, 3DO game discs, and PC-FX game discs are now identified from
  their own on-disc/structural evidence (Opera volume header, PC-FX boot
  sectors, ScummVM detection entries), never from a filename. Loose-ROM
  identity for NES, Game Boy / Game Boy Color / Game Boy Advance, and N64
  is verified from cartridge headers, and PlayStation, Saturn, Dreamcast,
  PSP, PS3, and original Xbox disc identity is promoted into the game
  reports.
- **Canonical optical fingerprinting.** A representation-independent
  fingerprint of an optical disc's actual data content, so the same disc
  in CUE/BIN and in CHD form compares as equivalent, and a
  chdman MODE1 conversion can be checked against its source.
- **Verified CUE/BIN -> CHD conversion.** A deliberately narrow conversion
  path that only finalizes when the staged CHD independently reproduces the
  source's canonical optical fingerprint, run through the existing
  journalled transaction engine with rollback and crash recovery, plus a
  GUI workflow ("Convert discs" on Home) to preview, apply, and undo it.
- **CUE/BIN <-> CHD and equivalent-representation review.** Review tools
  for byte-different but content-equivalent optical discs and for
  equivalent N64 ROM representations, alongside the existing exact-duplicate
  quarantine.
- **Whole-collection RomM-ready library planning.** Point EmuWiz at several
  platform libraries at once and get one combined, deterministic RomM
  layout plan across the whole collection, reusing the existing Playing
  Library / 1G1R election and single-platform RomM projection unchanged.
  The combined plan adds read-only preview checks the single-platform path
  cannot perform - missing source, unsafe (symlinked) source, an occupied
  destination, and a destination two platform inputs both claim - each
  reported, never auto-resolved. Apply reuses the existing journalled,
  no-clobber symlink transaction engine per platform.
- **Verified native launch and readiness for more emulators.** Verified
  native ScummVM launch execution, plus safe command planning and/or
  readiness reporting for PPSSPP, RPCS3, xemu, and Xenia, wired into the
  Doctor and Game Details readiness views.
- **Unified launch and identity architecture.** Launch now separates
  compatibility, verified identity, emulator/profile discovery, readiness,
  command planning, and execution. RetroArch core matching/preferences, MAME
  shortname authority, PCSX2 direct-content restrictions, and the launch
  evidence bridge are family-specific and fail closed when evidence is
  insufficient.
- **Additional identity and DAT evidence.** PS2 CHD identity, NGP/NGPC
  headers, Dreamcast specialist routing, Macintosh DC42 evidence, C64/tape
  ambiguity hardening, and Virtual Boy media recognition are represented
  conservatively. DAT identity, disk-only CHD set audits, set verdicts, and
  verified identity facts persist their provenance and freshness.
- **Cheats & Mods apply safety.** Selected verified PCSX2, Dolphin,
  RetroArch, and GameCube/Wii provider records can use the shared confirmed
  transaction path with journal/history and rollback where supported.
  Safe local mod-package inspection/planning exists, but unsupported formats,
  downloads, external installers, exact resume, CheatBase Stage 1, and a
  universal mod installer are not included.
- **Current documentation and diagnostics.** Architecture, launch support,
  front-door workflows, Doctor findings, and historical/superseded guidance
  now describe the current EmuWiz boundaries.
- **DAT collection completion reporting.** The DAT Sources page shows how
  complete a catalogued collection is against its managed DATs.
- **Managed DAT snapshot provenance and local revision rollback.** Managed
  DAT sources (MAME, Redump, TOSEC, No-Intro browser-assisted import)
  record which snapshot revision each catalogue came from, expose a
  "Revision history" view, and support rolling a source back to a previous
  local revision. Bulk DAT source validation surfaces unusable or
  misconfigured sources in one pass.
- **Home entry points for the major workflows.** The Home screen now has
  direct cards for Build RomM library, Convert discs, Find duplicate /
  equivalent games, Verify collection (DATs), Set up emulators, and
  Cheats & Mods, with clearer DAT collection-completion, revision-history,
  and rollback discoverability on the DAT Sources page.

### Changed

- **Transactional safety audit for the apply/rollback workflows.** The
  landed DAT-rename, Playing Library / RomM symlink, optical-conversion,
  and duplicate-quarantine apply/rollback paths were audited against
  TOCTOU, interrupted-apply, stale-journal, and rollback-refusal cases.
  No production safety regression was found; the existing fail-closed
  behaviour (no-clobber `renameat2`, double preflight, identity
  re-verification, ancestor-path confinement, honest crash reconciliation)
  is unchanged.
- **Cross-platform RomM destination-collision refusal is now proven.**
  Added regression tests showing that two per-platform RomM apply
  transactions that target the same destination path cannot overwrite each
  other or a user's originals - the second is refused by the shared
  engine's live filesystem check, in either hard-conflict mode and
  regardless of apply order.
- A large run of read-only identity, emulator-adapter, evidence-ingestion,
  and launch-planning groundwork merged in this range (explainable platform
  evidence fusion, normalized DAT matching and set identity, local emulator
  adapters and BIOS verification, universal source ingestion, reversible
  ROM header/SMD/N64 normalization observation, and RAR5 audit
  integration).

### Known limitations

- 3DO and PC-FX identity is read from 2048-byte-sector ISO images and from
  MODE1/MODE2 2352 CUE/BIN; 3DO and PC-FX identity from `.chd` is not yet
  supported and fails closed rather than guessing.
- CHD identity overall remains limited: PlayStation (pure-Rust track
  reader) and multi-track Dreamcast GD-ROM (only when the optional
  `chd-optical-specialist` build feature is enabled) are the supported
  cases; other platforms' CHDs are refused.
- Not every emulator or platform has verified native launch support; some
  emulators expose readiness/command-planning only, and unverified inputs
  fail closed rather than launching.
- The whole-collection RomM planner produces the combined plan and the
  per-platform apply transactions, but is driven through the existing
  Playing Library / RomM GUI rather than a dedicated multi-platform wizard.
- Reversible ROM header / SMD / N64 normalization is observation only in
  this release; no ROM is rewritten.

## v0.8.0-alpha (2026-08-18)

Frontend Profiles / RomM Library Views and repair-workflow release
("Alpha 2.0"). See
[`docs/releases/v0.8.0-alpha.md`](docs/releases/v0.8.0-alpha.md) for full
release notes.

### Added

- **Library Views** (Frontend Profiles / RomM): named, symlink-based
  organized folder trees generated from the existing catalogue, in a
  `Generic` (`{platform}/{filename}`) or `Romm` (`roms/{slug}/{filename}`)
  layout, planned (preview) and applied (create/repair/remove) as two
  separate, explicit steps. Always derived - never copies, moves, renames,
  or modifies an original archive.
- A centralized media registry as the single source of truth for which
  file extensions EmuWiz recognises and how each persists, shared by
  scanning, rescanning, and the filesystem watcher (closing a real drift
  where `.gcz`/`.rvz`/`.wbfs`/`.ciso` were scan-recognised but
  watch-blind).
- Loose Commodore `.d64`/`.g64` (C128) and MAME `.chd` (Neo Geo CD, Sega
  CD, arcade, redump CD/DVD sets) recognised as catalogued media, plus a
  `neocdz` folder alias for Neo Geo CD.
- Trusted local DTD diagnostics: a Logiqx DAT's `DOCTYPE` external
  identifier is resolved against a short, explicit, local-only allowlist
  with real provenance diagnostics, replacing the previous blanket
  "accepted as inert text" note. Read-only, local-only, no network
  request, no DTD schema validation claimed.
- A whole-library Repair Center: a transaction-based, journal-checkpointed,
  no-clobber rename executor with crash-safe recovery/reconciliation and
  rollback, a whole-library repair planner (CLI `repair scan`/`plan`/
  `apply`), a Repair Review GUI (preview, select, apply, always re-scanning
  and re-proving the plan before mutating anything), Repair History with
  safe undo, and duplicate-content quarantine/review (byte-identical
  duplicates safely moved to a reversible `.emuwiz-quarantine` folder,
  never permanently deleted; groups with no unique objective survivor are
  left needs-review, never guessed at).
- GUI "Scan library for repairs": runs the same whole-library repair-scan
  engine the CLI already had, on a background thread, and loads a
  successful result directly into Repair Review.
- A drillable, bounded (1000-entry-capped, honestly-reported-when-truncated)
  skipped-file list in the GUI, alongside the existing exact aggregate
  skip counts.

### Changed

- Library View Apply hardened: every Create/Repair/RemoveStale/
  managed-directory-cleanup path now verifies destination containment via
  canonicalization (closing a symlink-escape class of bug), and
  Create/Repair re-verify the source target's existence, type, source-root
  containment, and recorded size/mtime fingerprint immediately before
  mutating anything.
- Rename-transaction restart recovery now reconciles a transaction-level
  status left stuck at `Applying` (a final journal write that failed to
  land after every entry had already durably settled) using the same
  completion rule the executor's own happy path already applies, and fails
  closed whenever that outcome cannot be proven. The GUI's fresh-restart
  load path and its already-open-page recovery refresh now share this
  reconciliation.
- Bounded 7z member DAT verification, CHD v5 header identity and disk
  identity evidence, dependency-aware (Stage 2d) and conservative Stage 1/2
  set-completeness semantics, nested software-list DAT member indexing,
  safe outer-archive renaming, optional fd-pinned RAR5 verification, and a
  No-Intro/SMS DAT semantics fix (verified status and `cloneofid`
  handling) all merged in this range.

### Known limitations

- ES-DE frontend output is not implemented (typed placeholder, fails
  closed rather than falling back to `Generic`).
- RomM Library View identity-cache server-ID validation is deferred (a
  deliberate, documented choice - not an oversight).
- CUE/BIN, GDI, and M3U grouping are not implemented; the media registry
  recognises single files only.
- A `.chd` extension alone is never sufficient platform identity by
  itself.
- No claim of broad Libretro-extension support - the media registry
  covers only the specific formats added in this range.

## v0.7.2-alpha (2026-08-13)

Archive-aware DAT verification release ("Alpha 1.2"). See
[`docs/releases/v0.7.2-alpha.md`](docs/releases/v0.7.2-alpha.md) for concise
release and upgrade notes.

### Added

- Production, read-only DAT verification for individual members of ZIP
  archives, with member evidence kept separate from loose-file evidence and
  excluded from rename proposals.
- Bounded archive preflight and safety controls, including entry and byte
  budgets, decompression-ratio checks, cancellation, CRC completion, and
  outer-file identity revalidation.
- Format-neutral archive-member groundwork and a hardened, read-only 7z
  reader for future integration. 7z DAT verification is not yet a production
  audit path.

### Changed

- DAT index evidence now preserves each ROM entry's `status` and `merge`
  provenance.
- Logiqx DAT sizes accept both decimal and `0x`/`0X`-prefixed hexadecimal
  values, including real-world MAME values such as `size="0x80000"`.
- CI avoids duplicate branch-push runs for pull requests while retaining
  pull-request validation, main-branch push validation, and manual dispatch.

### Known limitations

- ZIP-member verification is read-only. Archive members are not renamed and
  ZIP archives are never rewritten or recompressed.
- The production ZIP path supports Stored and Deflate members; encrypted,
  nested, malformed, and unsupported-codec members fail closed.
- 7z support remains groundwork only. RAR, CHD verification, NES header
  normalization, and set-completeness modelling are not included.

## v0.7.1-alpha (2026-08-13)

Stabilization release ("Alpha 1.1"). This release-prep pass (PR #41) itself
introduces no new implementation - it is a docs, version-bump, and changelog
change only. Alpha 1.1 *as a release*, however, does ship real user-facing
functionality: everything merged to `main` between `v0.7.0`'s tag and this
release-prep work, consolidated here into a single tagged, installable build
alongside a correction of stale documentation. See
[`docs/releases/v0.7.1-alpha.md`](docs/releases/v0.7.1-alpha.md) for
installation, upgrade, and validation guidance.

### Added

- RomM identity-provider integration: a read-only RomM client and adapter
  (token-based auth, capability inspection, provider-relative paths, bounded
  adaptive page sizing) with a CLI surface and GUI configuration, browsing,
  and selected-game identity flow (`crates/archivefs-core/src/identity_source/romm/`,
  `crates/archivefs-cli/src/romm_identity.rs`,
  `crates/archivefs-gui/src/romm_source.rs`, `romm_config.rs`, `romm_browse.rs`,
  `romm_game.rs`).
- RomM cover-art and platform-artwork workflows: RomM cover artwork shown in
  Gamer View, plus managed platform-artwork import with canonical naming and
  33 curated images (#5, #6).
- Cheat Sources GUI (policy Milestone 1), including cheat source health
  surfaced in the GUI, CLI `list`, and `info` output, backed by a read-only
  cache probe (#4, #16).
- DAT Sources GUI Stage 1: registry, validation, and read-only audit, plus
  usability follow-up for warning presentation, audit progress, and
  deterministic cancellation (#7, #11).
- Games-only DAT content policy: a safe, explicit filter that scopes
  structured category/type/content_type trust to No-Intro DATs, with GUI
  selection of the Games-only mode (#29).
- Read-only DAT rename planning: builds a canonical-filename rename plan from
  an audit and the effective matching policy, with collision and symlink
  detection surfaced before anything is proposed for apply (#14).
- Gated DAT rename apply: a durable, journal-backed transaction executor that
  preflights the whole batch, journals it before any mutation, applies
  approved entries one at a time with a no-clobber rename primitive, confirms
  each rename against the filesystem, and supports rollback. Includes crash
  recovery that reconciles in-flight transactions found on restart (#15).
- Classifier-version enforcement on rename apply: a plan built under a
  different classification-rules version is now rejected before any journal
  write or mutation, with a "regenerate the plan" message instead of a silent
  or partial apply (#39).
- Installer ownership hardening: asset ownership is now tracked by SHA-256
  content identity instead of mtime/pathname heuristics, with safer backups,
  stricter manifest parsing (manifest content following the end marker is
  rejected), and foreign-file-collision detection preserved across
  `--replace-foreign` reruns (#38).
- Linux desktop integration: an EmuWiz application icon and desktop launcher
  entry (`io.github.kiehntre.emuwiz`) (#33).
- Platform identity enrichment from RomM and verified DAT evidence, with
  conflict handling when an authoritative platform disagrees with a strong
  independently-derived identity (#17).
- Canonical ROM organisation into a user-configured master ROM root, including
  a GUI page, CLI commands, and journaling that only records
  actually-created platform directories (#18).
- BSFree GameCube cheat install: supported BSFree GameCube codes applied
  through the existing Dolphin adapter (#21).
- BSFree Wii verified-subset cheat install, generalising the existing Dolphin
  dedup analysis to share the Wii pipeline. A distinct, later addition on top
  of the GameCube install path above, not a fold-in of it (#28).
- First-run and empty-state polish: a genuinely missing config is treated as
  first-run rather than an error, with a first-run hint instead of a bare OS
  error (`crates/archivefs-cli/src/main.rs`) (#8, #9).

### Changed

- User-facing product naming changed from ArchiveFS to EmuWiz throughout the
  GUI, CLI help text, and documentation. This is a display-name and
  documentation change only: crate names, binary compatibility aliases,
  `~/.config/archivefs` / `~/.local/share/archivefs` legacy paths,
  `ARCHIVEFS_*` environment variables, and the `archivefs-v*` release
  artifact naming scheme are unchanged and remain supported indefinitely
  (#26, #37).
- App-directory resolution now prefers EmuWiz's own XDG paths
  (`~/.config/emuwiz`, `~/.local/share/emuwiz`) and transparently falls back
  to the legacy ArchiveFS paths when only they exist; resolution is read-only
  and never copies, moves, or overwrites data (#26).
- Beta 1 visual language and UX pass: a consistent friendly primary visual
  language, simplified beginner-gamer presentation, clearer Doctor/audit
  diagnostics, and general beta-era UX cleanup (#19, #20, #22, #23).
- Getting Started Home page: a task-oriented default view for first-run and
  returning users (#10).
- DAT diagnostics now classify severity, group repeated findings by type, and
  show live audit context including duration and a shortened scan folder
  (#12).
- DAT matching policy is now persisted and user-configurable, with an
  Effective Policy Summary shown in the GUI (#13).

### Fixed

- README's `--replace-foreign` description corrected to match actual backup
  behavior.
- `docs/security.md` reconciled with current shipped behavior: source
  archives are described accurately (mount/inspection is read-only; DAT
  rename/apply is a separate, explicitly-gated mutation path with preview,
  classifier-version and generation checks, preflight, a durable journal, and
  no-clobber renames), the config-path section now describes the EmuWiz-first
  with legacy-fallback resolution instead of implying `~/.config/archivefs`
  is the only location, and the document now acknowledges the network- and
  config-writing behavior of the RomM, RetroArch, Dolphin, Xenia,
  GameHacking, and BSFree provider/emulator-profile workflows.
- README's release install walkthrough updated off the stale `v0.5.0-alpha`
  example to the current release process.

### Dependency security

- Updated `quick-xml`, which is used at runtime by `archivefs-core` to parse
  Logiqx DAT/catalogue XML, from 0.39.4 to 0.41.0, resolving
  RUSTSEC-2026-0195 and RUSTSEC-2026-0194 (#3).
  See [`docs/DEPENDENCY_SECURITY.md`](docs/DEPENDENCY_SECURITY.md) for the
  full advisory record.

### Documentation

- Extensive documentation reconciliation with current-main behavior,
  including a loose-ends audit, EmuWiz reference cleanup, and quarantine of
  stale pre-rename material (#35, #37).
- Corrected `docs/security.md` and `SECURITY.md` to accurately describe the
  RomM endpoint policy's DNS-rebinding coverage (validation-time resolution
  reduces but does not eliminate the risk; the actual connection is
  independently re-resolved by `ureq` and not pinned to the validated
  address) and to state precisely that all redirects are refused
  unconditionally, never followed after "validation" (#41).

Note: archive-aware DAT verification, CHD verification, ZIP-member
verification, NES header normalization, B2/split-archive grouping, explicit
wrong-platform diagnostics, and 7z/RAR support remain research-only
(`docs/research/`) and are **not** part of this release.

## v0.7.0 (2026-08-01)

This is the approved v0.7 release scope. See
[`docs/releases/v0.7.0.md`](docs/releases/v0.7.0.md) for installation,
upgrade, workflow, and validation guidance.

### Added

- A canonical registry of 74 platforms and 311 explicit aliases, with
  `Confirmed`, `Probable`, `Ambiguous`, and `Unknown` evidence states and
  manual assignments taking precedence over automatic detection.
- Bounded Atari ST disk recognition: FAT12/geometry validation for raw `.st`
  images and Pasti container validation for `.stx` images. Structurally valid
  `.st` evidence remains non-conclusive unless corroborated; valid `.stx`
  evidence is Atari ST-specific.
- Verified Wii WBFS identity, including the embedded six-character Dolphin
  Game ID, disc number, revision evidence, region, and persisted provenance.
- GameHacking.org providers for PS2, GameCube, and Wii, including offline
  browser-assisted Wii page import and partial-cache matching. The validated
  SMNE01 fixture/page produces 121 parsed entries: 98 supported and 23 blocked
  or unknown.
- Optional BSFree Archive source lifecycle: explicit download or local import,
  strict schema validation, immutable/query-only SQLite access, 44 explicit
  system mappings through the canonical registry, 11 device classifications,
  bounded search/pagination, GUI browsing, and typed CLI JSON.
- Doctor Stages 1A, 1B, and 1C-A: read-only findings, narrowly bound safe
  repairs, environment checks, storage/profile diagnostics, managed-cheat
  diagnostics, and grouped historical mount results.

### Improved

- Gamer View now has a fixed-height platform shelf with Previous/Next controls,
  wheel, trackpad, drag, keyboard, and TV/Moonlight-friendly navigation.
- Dolphin profile resolution distinguishes running and manually selected
  profiles, recognises AppImage `-u`/`--user` roots, and uses the Flatpak
  data-tree `GameSettings` location.
- Cheat installation for supported PS2, GameCube, and Wii formats uses explicit
  preview, atomic application, verification, History, managed-only removal,
  and Undo while preserving unrelated emulator configuration.
- Platform detection reads signatures through symlinks only when both link and
  resolved target satisfy the configured trusted-root policy.
- Large repeated Doctor histories are grouped without discarding their full
  structured CLI/JSON findings.

### Fixed

- `RESOURCE.GEN` in ScummVM game folders no longer becomes Mega Drive merely
  because `.gen` is shared.
- Loose PS2 disc images and symlinked in-root ISOs retain verified identity
  rather than relying on filenames.
- Wii cached matching is one-shot and generation-keyed, so repeated GUI frames
  cannot respawn an endless high-CPU lookup.
- Wii browser-assisted imports can bootstrap a trusted single-game partial
  cache without requiring a complete online catalogue crawl.
- Dolphin Flatpak targets resolve under
  `~/.var/app/org.DolphinEmu.dolphin-emu/data/dolphin-emu` rather than the
  unrelated configuration tree.

### Safety

- Source archives, ROMs, and disc images remain read-only. Structural disk
  inspection is cancellable and limited to 64 KiB total, 1 KiB per read, a
  32 KiB maximum offset, a 4 MiB raw-floppy cap, and a 32 MiB STX cap.
- `DetectionEvidence.conclusive` explicitly separates valid structure from
  evidence that uniquely settles a platform; valid FAT12 alone never becomes
  an automatic exact Atari ST claim.
- GameHacking Cloudflare/challenge responses are typed, never cached as valid
  content, and fall back to exact cached data without retry loops.
- BSFree performs no automatic network access, opens its database read-only and
  query-only, never migrates it, and exposes no installation action in Stage 1.
- Schema remains version 6 with migrations exactly `0001` through `0006`.

### Manual validation

- The `v0.7.0-rc.1` artifact passed real Sunshine desktop GUI testing before
  promotion to this stable release.
- Gamer View's fixed-height platform shelf, card alignment, and navigation
  controls were verified on the real desktop.
- Atari ST presentation was verified with the integrated `.st`/`.stx`
  detection behavior.
- BSFree was verified as Ready and browse-only, with no BSFree Install action.

### Known limitations

- BSFree is browse-only. It neither converts nor installs codes, and its
  platform/title matching may return several ambiguous revisions.
- Malformed, cracked, padded, or loader-modified Atari ST `.st` images whose
  FAT12 geometry cannot be verified remain Probable from contextual/extension
  evidence rather than being promoted.
- ZIP-contained identity, CHD, RVZ, and generic BIN identity remain incomplete
  for some platforms and layouts.
- Some emulator-specific cheat formats and destinations remain unsupported;
  ambiguous, unknown, placeholder-bearing, revision-mismatched, or unsupported
  master-code entries remain non-installable.
- Stored historical platform findings may retain their old classification
  until the relevant source is rescanned.
- Symlink signature scanning is available only through trusted-root-aware
  inspection paths; arbitrary or escaping symlinks remain refused.

## v0.7.0-rc.1 (historical candidate)

Commit `113b508bd6839309cfd9e25d054094cc27112860` was the manually approved
release candidate promoted to v0.7.0. Its original candidate notes remain at
[`docs/releases/v0.7.0-rc.1.md`](docs/releases/v0.7.0-rc.1.md).

## Historical pre-RC integration notes

### Gamer View

- Platform Artwork Pack v1 replaces temporary exact-platform abstract glyphs
  with 17 original/generated PNG hardware illustrations embedded in the GUI
  executable. Exact, case-insensitive aliases cover Acorn Archimedes, Amiga,
  Dreamcast, Game Boy, GameCube, Mega Drive/Genesis, Nintendo 64, PlayStation
  1/2/3, Saturn, SNES/Super Famicom, Switch, Wii, Wii U, Xbox, and Xbox 360.
- Artwork resolution is now valid custom local PNG, exact bundled PNG,
  category glyph, then Unknown. Custom safety limits and precedence are
  unchanged; bundled images require neither network access nor installed
  source-tree files and decoded textures are cached.
- The one-row responsive platform shelf, filtering, selected/focus states,
  labels, counts, tooltips, and narrow-window behavior remain unchanged.
- Platform hardware illustrations are now prominent, and compact game rows
  again show cached artwork: local per-game PNG, platform artwork, then
  Unknown.
- Increased hardware illustrations to 108 pixels in 142-pixel cards and game
  thumbnails to 56 pixels in compact 64-pixel rows after manual readability
  testing, without cropping or stretching transparent PNGs.

### Cheats & Mods

- GameHacking native PCSX2 section headers, authors, and multiline
  descriptions are now retained, so selectable entries show their real cheat
  names and notes instead of generic `Cheat N` placeholders.

- Replaced the incomplete single-page GameHacking PS2 lookup with a resumable,
  rate-limited local index catalogue covering every numbered public PS2 index
  page. Runtime matching now prioritizes normalized serial/CRC/region evidence;
  title-only and ambiguous results are shown for explicit confirmation before
  one native PCSX2 export is requested. Downloaded index/catalogue data remains
  private cache data and is not shipped or committed.

- Added the general GameHacking.org provider core with PS2/PCSX2 as its first
  adapter. It checks one selected local-library game at a time, fails closed on
  serial/CRC/region conflicts, caches public pages and native PNACH exports,
  preserves author/description/source provenance, and rate-limits bounded
  fixed-origin HTTPS requests.
- Selected GameHacking.org cheats can be previewed and installed under the
  verified local PCSX2 CRC through ArchiveFS's existing confirmation, backup,
  journal, and Undo transaction flow. No crawler, automatic fetch, PNACH
  conversion, ROM modification, or user-file overwrite without confirmation
  was added.
- GameHacking HTML no longer requires strict UTF-8: declared HTTP charsets are
  honoured and other pages use safe lossy decoding while original response
  bytes remain unchanged in the cache.

### Documentation

- Expanded the platform artwork manifest with every bundled filename, alias,
  encoded size, alpha/padding inspection, runtime format, offline guarantee,
  provenance statement, fallback behavior, and rejection record.
- Added `docs/GAMEHACKING_PROVIDER.md` covering provider scope, identity gates,
  caching, rate limiting, provenance, native export, and future adapters.

## v0.7.0-alpha (historical candidate notes; not tagged)

See [`docs/releases/v0.7.0-alpha.md`](docs/releases/v0.7.0-alpha.md) for the
full narrative release notes, installation instructions, and manual QA
summary. This entry groups the same changes by area. The published annotated
tag peels to source commit `908c00da23303216cd28563a00b4ec835bc87207`.

### Gamer View

- New default navigation shell: a single-screen Gamer View (search,
  platform-first game list, selected-game action panel) alongside the
  existing, fully-preserved Advanced View. Reached via a small gear menu
  from Gamer View; Advanced View always shows an obvious "Return to Gamer
  View" action.
- A visual platform picker (small original vector glyphs, name, and game
  count per platform) replaces the earlier plain text filter chips, with
  category fallbacks (console, handheld, computer, arcade, optical-disc,
  cartridge, unknown) for platforms without dedicated artwork.
- An optional custom-artwork directory can override built-in artwork with
  the user's own local PNG files, matched by canonical platform id
  (`gamecube.png`, `ps2.png`, etc.); bounded decode limits (1 MiB
  file size, 1024x1024 pixels) and safe fallback to the built-in glyph on
  any rejection or malformed file.
- The game list uses the full remaining window height and scrolls
  independently of the fixed selected-game panel; selected rows have
  stronger visual emphasis, and the action panel visually separates the
  primary action (Mount/Unmount) from secondary actions (Cheats & Mods,
  Details, Open location) and Undo.
- Selecting Cheats & Mods from Gamer View opens the existing workflow
  already scoped to the selected game (no separate archive picker), with
  an explicit "Back to games" action.

### Cheats & Mods

- Direct read-only discovery for GameCube/Wii `.iso`, `.gcm`, `.gcz`,
  `.rvz`, `.wbfs`, and `.ciso`, preserving visibility when exact identity is
  unavailable.
- Canonical platform resolution and persistent source-level assignments
  with explicit preview and safe reclassification.
- A new read-only `cheat-provider-coverage` CLI command audits existing
  Dolphin and RetroArch catalogue coverage for a bounded, exact selection
  of up to 32 archive IDs, reporting compatible/rejected/duplicate/conflict
  counts and honest no-match reasons without exposing local paths. See
  [`docs/CHEAT_PROVIDER_COVERAGE.md`](docs/CHEAT_PROVIDER_COVERAGE.md).

### Emulator adapters

- Xenia Canary patch lookup and confirmed installation/rollback.
- Dolphin Gecko definitions can be installed and rolled back through the
  verified transaction engine; Gecko and Action Replay content are
  distinguished, and only Gecko is ever installed through the approved
  provider path.
- PCSX2: core identity (verified executable CRC, optional serial/region),
  profile discovery, a strict PNACH parser/renderer, and a
  transaction-backed install/Undo path are now implemented in
  `archivefs-core`, proven by an automated end-to-end test suite. **This is
  not yet reachable from the CLI or the GUI** - the GUI's PCSX2 workflow
  still shows "installation unavailable" (recognition-only wiring was
  added this release), and no CLI subcommand exists for it yet. No
  approved downloadable ordinary-cheat catalogue is bundled for PCSX2.

### Safety and Undo

- Every Cheats & Mods install across RetroArch, Dolphin, and Xenia goes
  through the same shared transaction engine: explicit preview, separate
  confirmation, verified backup before any replacement, a written journal,
  and preview-then-confirm rollback.
- An in-flight Cheats & Mods transaction, and a rollback preview/review in
  progress, both now survive switching between Gamer View and Advanced
  View or navigating away and back - neither is silently reset just
  because a different page is rendered.
- Selection-generation guards and consistent focused/multi-selection
  clearing across platform-filter changes prevent an async result for one
  game from being applied to a different, later-selected game.
- Every bulk action (Mount All, Unmount All, missing-entry removal, "Mount
  selected", bulk platform assignment/clear) now shows a preview and the
  exact item count before any confirmation; 1-25 items use a normal
  confirmation, more than 25 requires typing the exact count. Mount All is
  not reachable from Gamer View at all.

### Coverage reporting

- `cheat-provider-coverage` (see "Cheats & Mods" above) is a read-only,
  bounded audit distinct from installation: it reports what an *existing*
  local catalogue can match today, with fail-closed region/revision
  handling, and makes no gameplay-coverage claim. See
  [`docs/CHEAT_PROVIDER_COVERAGE.md`](docs/CHEAT_PROVIDER_COVERAGE.md) for
  exactly what a zero-match can mean for each provider.

### Release engineering

- A canonical, locally runnable release builder and independent artifact
  verifier with deterministic archive metadata, privacy checks, malformed-
  artifact rejection, version consistency, and two-build reproducibility
  proof.
- Split pull-request CI gates for formatting, Clippy, workspace tests,
  locked release builds, dependency/security audit, artifact verification,
  and reproducibility. CI candidates are retained for 14 days and are not
  published as releases.

### Dependency security

- Updated the `eframe`/`egui` GUI dependency family from 0.32.3 to 0.34.3,
  removing the unmaintained `ttf-parser`/`owned_ttf_parser`/`ab_glyph`
  font-parsing chain entirely (RUSTSEC-2026-0192).
- Updated `quick-xml`, which is used at runtime by `archivefs-core` to parse
  Logiqx DAT/catalogue XML, from 0.39.4 to 0.41.0, resolving
  RUSTSEC-2026-0195 and RUSTSEC-2026-0194.
- Both online and cached `cargo audit` runs are clean with no advisory
  ignore added. See [`docs/DEPENDENCY_SECURITY.md`](docs/DEPENDENCY_SECURITY.md).

### Documentation

- Added [`docs/GUI_NAVIGATION_RESET_DESIGN.md`](docs/GUI_NAVIGATION_RESET_DESIGN.md),
  [`docs/PLATFORM_ARTWORK.md`](docs/PLATFORM_ARTWORK.md),
  [`docs/PCSX2_CHEAT_ADAPTER.md`](docs/PCSX2_CHEAT_ADAPTER.md),
  [`docs/CHEAT_PROVIDER_COVERAGE.md`](docs/CHEAT_PROVIDER_COVERAGE.md),
  [`docs/DEPENDENCY_SECURITY.md`](docs/DEPENDENCY_SECURITY.md), and
  [`docs/releases/v0.7.0-alpha.md`](docs/releases/v0.7.0-alpha.md).

### Changed

- Platform selection is shared by Library, Mount, and Cheats & Mods, and
  now also drives Gamer View's platform picker.
- Beginner-facing cheat and patch states use plain language; diagnostics
  remain available under Details.

### Known limitations

- PCSX2 install/Undo exists only in `archivefs-core` today - not reachable
  from the CLI or GUI (see "Emulator adapters" above); no approved
  downloadable ordinary-cheat catalogue is bundled.
- Dolphin and RetroArch catalogue coverage is not universal and varies by
  game, platform, region, and revision evidence; ambiguous/tied RetroArch
  matches remain fail-closed rather than guessed.
- Custom platform artwork supports local PNG only; runtime SVG rendering of
  the on-disk built-in `.svg` assets (and of a custom SVG override) remains
  deferred - built-in artwork renders as a native vector glyph instead.
- Native Wayland GUI startup has not been manually proven in the current
  development/QA environment (only X11 was available); it is not claimed
  as manually tested.
- Some `egui` 0.34 deprecated compatibility entry points remain in use,
  behind an explicit, documented allowance - migrating them to the
  preferred native APIs is deferred to a dedicated follow-up.
- Mount Queue's own confirmation dialog does not yet have the >25
  typed-count escalation described above under "Safety and Undo" (Mount
  All, Unmount All, and the other listed bulk actions do).
- The GUI-foundation presentation/safety modules
  (`view_mode`/`status_wording`/`game_presentation`/`bulk_confirmation`/
  `selection_guard`) are integrated into the codebase but are not yet
  consumed by the active, already-tested inline Gamer View implementation.
- RVZ identity inspection is bounded and requires a readable direct header;
  malformed or unsupported layouts remain visible with an honest terminal
  status instead of being hidden or left loading.
- A database opened by this build is migrated forward to schema 5. Older
  builds reject that schema, so application downgrade requires a
  pre-upgrade database copy; in-place downgrade is not supported.

## v0.6.0-alpha (development baseline; not tagged)

Historical development baseline merged after `v0.5.0-alpha`; it was not tagged
before the v0.7 integration work began. See
[`docs/RELEASE_NOTES_v0.6.0-alpha.md`](docs/RELEASE_NOTES_v0.6.0-alpha.md) for
a narrative overview and
[`docs/MANUAL_QA_v0.6.0-alpha.md`](docs/MANUAL_QA_v0.6.0-alpha.md) for the
manual acceptance plan.

### Added

- **Shared verified game identity**: bounded, read-only PS2/GameCube/Wii
  disc-identity extraction (product code, Game ID, revision, and, for PS2,
  PCSX2's executable CRC) from a local ISO or single-ISO ZIP, shown as an
  explicit `Verified`/`Candidate`/`Missing`/etc. evidence state rather than a
  guessed name. Feeds exact matching in the PCSX2 and Dolphin adapters. See
  [`docs/SHARED_GAME_IDENTITY.md`](docs/SHARED_GAME_IDENTITY.md).
- **Shared read-only Cheats & Mods preview and conflict detection** across
  all three adapters: a typed `Install new` / `Already installed` /
  `Replace different` / `Conflict` / `Ambiguous` / etc. report with no apply
  path of its own. See
  [`docs/SHARED_CHEAT_PREVIEW.md`](docs/SHARED_CHEAT_PREVIEW.md).
- **Shared safe apply, backup, journal, history, and rollback foundation**: a
  bounded transaction pipeline with atomic temp-file-then-rename writes,
  verified never-overwritten backups before any replacement, schema-versioned
  journals, truthful partial-success reporting, and rollback that blocks on
  user-modified content or a missing/changed backup. See
  [`docs/SHARED_SAFE_APPLY_ROLLBACK.md`](docs/SHARED_SAFE_APPLY_ROLLBACK.md).
- **RetroArch GUI apply, history, and rollback**: an eligible exact or
  approved-strong RetroArch trusted-catalogue match can now be applied
  through the shared transaction engine directly from Cheats & Mods -
  preview, explicit confirmation (with a separate, non-preselected
  replacement approval), background execution, and a result shown as
  success, partial success, or failure. History & Logs can open the exact
  operation and preview/confirm its rollback. PCSX2 and Dolphin remain
  preview-only - see [`docs/RETROARCH_GUI_APPLY_HISTORY.md`](docs/RETROARCH_GUI_APPLY_HISTORY.md).
- **RetroArch trusted catalogue download and management**: the Sources page
  now owns catalogue retrieval end-to-end - Download/Update/Verify with an
  explicit review-then-confirm dialog before any network access, background
  retrieval with cancellation, and an activated snapshot that Cheats & Mods
  matches against immediately. See
  [`docs/RETROARCH_CHEAT_SOURCES.md`](docs/RETROARCH_CHEAT_SOURCES.md).
- **Recently Found**: a new navigation page listing only the newest
  completed scan's added archives, in exact path order, backed by a
  persistent append-only observation log and bounded to 10,000 entries with
  explicit truncation reporting. Reuses the existing Library table
  (search/filter/sort/selection all remain available). See
  [`docs/LIBRARY_SCAN_USABILITY.md`](docs/LIBRARY_SCAN_USABILITY.md).
- **Mega Drive/Genesis loose-ROM recognition**: `.gen`/`.smd` files are
  recognized case-insensitively; ambiguous `.md`/`.bin` files are recognized
  only when located under an exactly-named Mega Drive/Genesis folder
  component (`megadrive`, `mega-drive`, `genesis`, `sega-genesis`, and
  similar aliases), never from the filename alone - so an unrelated
  `README.md` outside such a folder is never imported. See
  [`docs/LIBRARY_SCAN_USABILITY.md`](docs/LIBRARY_SCAN_USABILITY.md).

### Changed

- Settings, Doctor, About, Sources, Library Views, and History & Logs now
  share one scrollable-page wrapper supporting mouse wheel, touchpad, Page
  Up/Down, Home, and End, recalculated on resize or Activity-panel
  expansion. Cheats & Mods retains its own scroll region and does not yet
  use this wrapper - see Known limitations.
- Library database schema version 4 adds persistent per-scan counters for
  unchanged, skipped-unsupported, and skipped-ambiguous files, so scan
  summaries can report them without generating one activity event per file.

### Security

- The shared apply pipeline reopens every source no-follow, rejects symlink
  components and special files, and compares device/inode/size/mtime around
  every read before trusting a digest.
- Every shared-apply transaction acquires an exclusive advisory lock on its
  one destination root (5-second timeout, released on drop), and one
  transaction always has exactly one destination root, so lock ordering is
  deadlock-free by construction.
- A confirmed apply is bound to a SHA-256 plan ID covering the exact
  adapter, archive, identity, profile, destination, and action set; any
  context change between preview and confirmation fails closed rather than
  silently re-planning.
- A journal-write failure that happens *after* a destination write already
  succeeded is reported as `partial_failure`, never as silent success or an
  opaque hard failure.
- Rollback re-derives a fresh preview immediately before acting and blocks
  on user-modified destination content, a missing or changed backup, or an
  already-completed rollback (enforced by a separate, non-overwritable
  rollback marker).
- RetroArch catalogue Download/Update never touches the network until the
  user explicitly confirms a review dialog naming the provider and the
  exact ArchiveFS-managed destination; cancelling at any point before that
  confirmation writes nothing and leaves the previously active snapshot,
  if any, unchanged.

### Fixed

- **RetroArch catalogue parse-tolerance**: an individual malformed or
  unsupported entry in a downloaded trusted catalogue no longer affects
  validation of the whole snapshot. A catalogue that parses with a bounded
  number of excluded entries is now reported as usable
  (`CatalogueIndexState::UsablePartial`), with each excluded entry recorded
  individually rather than failing the entire snapshot.
- **Libretro catalogue archive size limits raised**: the per-entry limit is
  now 256 MiB (up from 64 MiB) and the total expanded-archive limit is now
  1 GiB (up from 256 MiB), matching the real size of the official
  `libretro-database` catalogue.
- **Stale Cheats & Mods "Stage 3" copy removed.** The GUI no longer shows
  "Archive matching and cheat installation are not yet implemented in this
  GUI workflow" anywhere - that copy predated RetroArch matching/apply and
  was left over by mistake.

### Known limitations

- PCSX2 and Dolphin remain **preview-only**: both have real verified
  identity and real read-only inspection of emulator-managed files, but
  neither has an approved, independently materialized source artifact to
  apply from, so neither offers Install/Apply/Enable/Disable/Rollback
  anywhere in the GUI.
- Mods remain planned and are not implemented; the Mods section of Cheats &
  Mods is a labelled placeholder, not a working feature.
- There is no cancellation once a shared-apply write has actually begun -
  only before it starts.
- Cheats & Mods does not yet use the shared scrollable-page keyboard
  wrapper the other listed pages use.
- Operation history in the GUI's History & Logs page remains in-memory for
  the current session; it is not yet persisted to disk.
- No general-purpose local or community cheat/mod import inspection
  pipeline exists; only the fixed, reviewed RetroArch trusted-source list
  can be fetched, never an arbitrary or user-supplied URL.

## v0.5.0-alpha

Released. `Cargo.toml` reads `0.5.0-alpha` and the `v0.5.0-alpha` tag exists.
See [`docs/RELEASE_NOTES_v0.5.0-alpha.md`](docs/RELEASE_NOTES_v0.5.0-alpha.md)
for the narrative overview and
[`docs/MANUAL_QA_v0.5.0-alpha.md`](docs/MANUAL_QA_v0.5.0-alpha.md) for the
manual acceptance plan used at the time.

Cheats & Mods reached its intended **three read-only emulator adapters**:
RetroArch, PCSX2, and Dolphin. Adapter expansion paused here - see
[`ROADMAP.md`](ROADMAP.md#medium-term-plans).

### Added

- **Three-adapter Cheats & Mods architecture.** Cheats & Mods now
  integrates three read-only emulator adapters - RetroArch, PCSX2, and
  Dolphin - each gated to its own platform(s) with explicit profile
  selection and no install/apply/rollback control anywhere. This is the
  intended stopping point for adapter expansion for now - see
  [`ROADMAP.md`](ROADMAP.md#medium-term-plans).
- Read-only PCSX2 profile and PNACH inspection in Cheats & Mods: discovers
  native, Flatpak, and explicitly supplied portable PCSX2 profiles, and
  inspects existing `cheats`/`cheats_ws`/`patches` directories and `.pnach`
  files - read-only, nothing written or created. Exact matching requires a
  separately verified PCSX2 executable CRC, which ArchiveFS does not yet
  have, so no exact match is ever claimed. No Install, Apply, Enable,
  Disable, or rollback control exists. See "PCSX2 read-only adapter" in
  [`docs/RELEASE_NOTES_v0.5.0-alpha.md`](docs/RELEASE_NOTES_v0.5.0-alpha.md)
  for full detail.
- Read-only Dolphin profile and Game INI inspection in Cheats & Mods:
  discovers native, Flatpak, and explicitly supplied Dolphin configuration
  roots, and inspects existing `GameSettings/*.ini` files for GameCube/Wii
  archives - read-only, nothing written or created, and no texture pack,
  graphics mod, resource pack, or Riivolution asset is inspected. Exact
  matching requires a separately verified Dolphin Game ID, which ArchiveFS
  does not yet have, so no exact match is ever claimed. No Install, Apply,
  Enable, Disable, or rollback control exists. See "Dolphin read-only
  adapter" in
  [`docs/RELEASE_NOTES_v0.5.0-alpha.md`](docs/RELEASE_NOTES_v0.5.0-alpha.md)
  for full detail.
- Redesigned desktop GUI navigation: `Mount`, `Selected`, `Active Mounts`,
  `Doctor`, `History & Logs`, `Settings`, and `About` are now dedicated
  pages, alongside the existing `Library`, `Sources`, `Health`,
  `Duplicates`, and `Library Views` pages. Mount adds a destination
  preview and an explicit mount queue reviewed on Selected before
  anything is mounted; Active Mounts adds confirmed normal unmount;
  Doctor gains a check summary and "Copy report"; History & Logs gains
  operation/result filtering, sorting, and log export; Settings and
  About surface backend-supported configuration, environment, and
  version information read-only. A shared visual system (`archivefs-gui`'s
  `ui` module: typed status badges, cards, buttons, empty/loading states,
  and a responsive page-width policy for laptop through ultrawide
  displays) replaced page-by-page ad hoc styling after an internal
  adversarial audit found the initial integration functionally sound but
  not visually release-ready; see `docs/FABLE_PROGRESS.md` and
  `docs/INTEGRATED_GUI_AUDIT.md` for that audit and rescue record.
- A first-class **Cheats & Mods** GUI workspace (`archivefs-gui`) that
  keeps exact archive context, RetroArch profile discovery, and trusted
  cheat-catalogue retrieval together in one page. It clearly labels
  matching, installation, and mod support as not yet available rather
  than hiding or fabricating those steps.
- A user-facing Cheats & Mods trust and safety model: every source is
  presented as **Trusted**, **Unverified**, or **Blocked**, with local
  safety scanning explicitly labelled planned/unavailable rather than
  silently absent. See
  [`docs/CHEATS_MODS_SAFETY.md`](docs/CHEATS_MODS_SAFETY.md) and the new
  [`docs/CHEATS_MODS_USER_POLICY.md`](docs/CHEATS_MODS_USER_POLICY.md).
- Guided RetroArch cheat setup (`retroarch-cheat-setup`): discovers safe
  native, Flatpak, and verified portable profiles, previews conservative
  matches against a local or trusted-source catalogue, and delegates
  approved changes to a journaled installer. See
  [`docs/RETROARCH_CHEAT_SETUP.md`](docs/RETROARCH_CHEAT_SETUP.md).
- A safe RetroArch cheat installer and journal-driven rollback
  (`retroarch-cheat-rollback`), with destination path safety checks,
  backups before any replacement, and read-only installation history and
  single-run inspection (`retroarch-cheat-history`,
  `retroarch-cheat-inspect`). See
  [`docs/RETROARCH_CHEAT_INSTALL.md`](docs/RETROARCH_CHEAT_INSTALL.md),
  [`docs/RETROARCH_CHEAT_ROLLBACK.md`](docs/RETROARCH_CHEAT_ROLLBACK.md), and
  [`docs/RETROARCH_CHEAT_HISTORY.md`](docs/RETROARCH_CHEAT_HISTORY.md).
- Trusted RetroArch cheat-catalogue retrieval
  (`retroarch-cheat-source-list`, `-fetch`, `-inspect`): a fixed,
  reviewed list of sources only - no arbitrary or user-supplied URLs -
  fetched over certificate-validated HTTPS into a bounded, validated,
  immutable local snapshot with SHA-256 digest and freshness reporting,
  with offline reuse of a previously fetched snapshot. See
  [`docs/RETROARCH_CHEAT_SOURCES.md`](docs/RETROARCH_CHEAT_SOURCES.md) and
  [`docs/RETROARCH_CHEAT_CATALOGUE.md`](docs/RETROARCH_CHEAT_CATALOGUE.md).
- Cheat-source cache maintenance: snapshot inventory, verification,
  pin/unpin, and preview-first pruning that keeps current, last-known-good,
  pinned, and unverifiable snapshots protected from deletion. All cache
  access across processes is coordinated by one bounded, timing-out
  advisory file lock. See
  [`docs/RETROARCH_CHEAT_CACHE_MAINTENANCE.md`](docs/RETROARCH_CHEAT_CACHE_MAINTENANCE.md)
  and
  [`docs/RETROARCH_CHEAT_CACHE_LOCKING.md`](docs/RETROARCH_CHEAT_CACHE_LOCKING.md).
- Database diagnostics now distinguish SQLite hot-header evidence, zeroed and
  truncated non-hot journals, malformed headers, and the extended
  `SQLITE_READONLY_ROLLBACK` recovery-required result. Catalogue status, list,
  health, alias/source/list-view previews, and normal GUI catalogue loading use
  the explicit read-only database path. The GUI retains scan worker handles,
  refuses to replace a scan already in progress, and waits for scan/source
  workers during normal shutdown; SQLite durability remains unchanged.
- `database-check` and `database-check --json`: bounded, structured,
  explicitly read-only SQLite health diagnostics with main-file metadata,
  rollback-journal/WAL/SHM evidence, journal mode, schema version,
  `quick_check`, and stable error classifications. The command never creates,
  migrates, repairs, checkpoints, or deletes database files. See
  [`docs/DATABASE_RECOVERY.md`](docs/DATABASE_RECOVERY.md).

- Managed library views: named, symlink-based organized views of the
  catalogue (`view list`, `view preview`, `view apply`, `view repair`,
  `view remove`), backed by `~/.config/archivefs/library_views.json` and a
  per-view JSON manifest under `~/.local/share/archivefs/library_views/` that
  tracks every symlink ArchiveFS created so `repair`/`remove` only ever touch
  paths ArchiveFS itself manages.
- Read-only PCSX2 patch-preview foundation (`pcsx2-patch-preview`): fetches a
  single compiled-in PCSX2 patch metadata endpoint into bounded memory and
  prints native/Flatpak installation candidates as a non-executable advisory
  plan. This is metadata-only preview - it does not download, verify,
  install, or enable any patch, and does not write anything to disk.
- An emulator-neutral patch adapter boundary (`EmulatorAdapter` trait and
  supporting types in `archivefs-core::patch_manager::adapter`), extracted
  from the PCSX2-specific code so future emulator adapters can be added
  without redesigning the shared orchestration. `ReadOnlyPcsx2Adapter` is
  currently the only implementation of this trait.
- An archive content inspector (`archivefs-core::inspector`) that classifies
  entries inside a supported archive without extracting it, and improvements
  to mount-readiness checks that use it.
- Expanded canonical retro platform recognition (additional entries in the
  folder-name platform alias table and related database/GUI support).
- A repository maintenance script (`scripts/barry-checkpoint.sh`) and its
  tests for automated project checkpointing. This is a development/tooling
  addition, not a user-facing ArchiveFS capability.
- `DEDICATION.md`, linked from the bottom of `README.md`.
- Read-only RetroArch environment discovery (`retroarch-environment`):
  detects a native and a Flatpak (user- and system-scope) RetroArch profile,
  locates and parses `retroarch.cfg` for twelve configured path purposes
  (System, Cores, CoreInfo, Saves, SaveStates, Playlists, Shaders, Overlays,
  Thumbnails, JoypadAutoconfig, Database, Cheats), and inventories installed
  Linux cores (`*_libretro.so`) plus their optional `.info` metadata. This is
  a sibling to the patch-preview adapter boundary, not part of it - see
  [`docs/RETROARCH_ENVIRONMENT.md`](docs/RETROARCH_ENVIRONMENT.md). Strictly
  read-only: no file is created, modified, or deleted; no process is
  spawned; no network call is made; no core is loaded.
- A read-only RetroArch cheat/patch destination preview
  (`retroarch-patch-preview`): for every present catalogue archive,
  previews per-game `.cht` cheat destinations (gated on exactly one
  installed core supporting the archive's own file extension) and IPS/
  BPS/UPS/Xdelta soft-patch sibling destinations, across every discovered
  RetroArch profile. Builds directly on the RetroArch environment
  discovery above rather than rediscovering any path, and makes no
  network call - unlike PCSX2, no RetroArch metadata source has been
  reviewed for this milestone. Does not implement `EmulatorAdapter` or
  produce an `AdvisoryPatchPlan`: RetroArch's multi-root, core-selection-
  ambiguous shape does not fit that PCSX2-specific trait/type, so this is
  a separate, narrowly-scoped `RetroArchAdvisoryPlan` instead. No PCSX2
  type, plan ID, JSON shape, or CLI output was changed. See
  [`docs/RETROARCH_PATCH_PREVIEW.md`](docs/RETROARCH_PATCH_PREVIEW.md).
- A bounded, read-only inventory of existing RetroArch `.cht`, `.ips`,
  `.bps`, `.ups`, and `.xdelta` artifacts, included in
  `retroarch-patch-preview` human and JSON output. It reports empty and
  occupied expected destinations plus duplicate, conflicting, ambiguous,
  and orphaned files; parses only bounded non-executable `.cht` metadata;
  and never follows artifact symlinks or modifies a file. See
  [`docs/RETROARCH_ARTIFACT_INVENTORY.md`](docs/RETROARCH_ARTIFACT_INVENTORY.md).
- Read-only RetroArch playlist identity and content matching: discovers
  and parses modern JSON `.lpl` playlist files from the already-discovered
  Playlists directory (bounded at 4 MiB per file, 1024 files and 65536
  total entries per profile) and uses them as additional evidence in
  `retroarch-patch-preview` - a playlist entry's own resolved content path,
  core association, and database name can now upgrade an `AmbiguousCore`/
  `UnsupportedNoCore` result to a precise `ExactCore` one when the evidence
  is unambiguous, without ever downgrading an already-correct extension-
  based match. No playlist is ever written, repaired, or created, and the
  binary `.rdb` database is never parsed. Purely additive to both
  `retroarch-environment --json` and `retroarch-patch-preview --json`
  (`format_version` stays `1` on each, per this project's documented JSON
  policy of allowing new fields without a version bump). See
  [`docs/RETROARCH_PLAYLISTS.md`](docs/RETROARCH_PLAYLISTS.md).
- Read-only RetroArch AppImage detection: scans a fixed set of default
  locations (`~/Applications`, `~/.local/bin`,
  `~/.local/share/applications`, `~/AppImages`, `~/bin`) and your XDG
  desktop-entry directories for `.desktop` files, entirely read-only and
  non-recursive, and feeds any detected AppImage into the existing
  environment/playlist/patch-preview pipeline. An AppImage sharing the
  native profile's own configuration (the common case) is attached to the
  existing native profile's new `app_images` field with no new profile
  created; an AppImage with verified evidence of a genuinely distinct
  configuration (the official AppImage-runtime portable-mode
  `.home`/`.config` sibling-directory convention, or an explicit
  `-c`/`--config` in its desktop launcher) gets its own profile instead,
  never a duplicate. Never executes, mounts, extracts, or FUSE-mounts an
  AppImage; never invokes an external tool; never writes or modifies an
  AppImage or `.desktop` file. Because a distinct-configuration AppImage
  inserts a 4th `profiles[]` entry between native and Flatpak/user,
  `retroarch-environment --json`'s `format_version` moves from `1` to `2`;
  `retroarch-patch-preview` needed no matching/orchestration changes at
  all, since it already iterates `environment.profiles` generically. See
  [`docs/RETROARCH_APPIMAGE.md`](docs/RETROARCH_APPIMAGE.md).

### Changed

- Rust CI reproducibility: the project now pins an exact Rust toolchain
  (`1.97.1`) via `rust-toolchain.toml`, and both `.github/workflows/ci.yml`
  and `.github/workflows/release.yml` install that exact version explicitly
  instead of a floating `stable` channel. See the
  [Rust toolchain policy](CONTRIBUTING.md#rust-toolchain-policy) in
  `CONTRIBUTING.md` for why.
- The desktop GUI's primary navigation moved from a single top tab bar to
  a persistent left-hand page list covering every destination above, with
  `Health`, `Duplicates`, and `Library Views` kept reachable as a
  secondary group rather than removed.

### Security

- Mount and unmount now verify their own postcondition instead of trusting
  the external `ratarmount`/unmount command's exit status alone: a mount is
  only reported successful if the destination is actually present in
  `/proc/self/mountinfo` afterward, and an unmount is only reported
  successful once the mount has actually disappeared.
- Source-folder scanning requires an explicit, absolute, non-root path,
  rejects duplicate or nested configured roots, refuses symlink path
  components, and never follows a symlink entry encountered below a valid
  root. Recursive scans are bounded by entry-count and depth limits.
- Catalogue refreshes now run inside one SQLite write transaction with a
  savepoint per source folder: a single failing source rolls back only its
  own writes and is recorded truthfully, a fatal failure rolls back the
  entire refresh, and a killed process can never leave a half-updated
  catalogue visible to the next read.
- Every process sharing a RetroArch cheat-source cache root now
  coordinates through one exclusive, directory-identity-based advisory
  lock with a deterministic five-second timeout - covering listing,
  inspection, retrieval, publication, inventory, verification, pinning,
  and pruning - instead of relying on filesystem timing alone. Locking is
  additional defense; every prune candidate is still independently
  revalidated (pin state, current pointer, hash, path, symlinks) at
  execution time regardless of the lock.
- Non-UTF-8 source-folder and archive-path handling was hardened
  end-to-end: a non-UTF-8 source root is rejected at the config boundary
  rather than silently altered, while archive names below a valid source
  remain exact, byte-preserving values throughout scanning and the
  catalogue.

### Fixed

- Bounded emulator-environment directory listings now use
  `symlink_metadata` directly, preserving their documented
  final-component no-follow contract even when a symlink target exists.
- An ambiguous float literal (`egui::Stroke::new(2.0, stroke_color)`) that a
  newer Rust compiler's stricter lint started rejecting was made explicit
  (`2.0_f32`). This was a compiler-drift break, not a logic change: the code
  had been correct and passing CI until an unpinned `stable` toolchain moved
  out from under it.
- The GUI's trusted cheat-source listing now correctly propagates a cache
  read/lock failure as an error message instead of a type mismatch that
  the cache-locking change above introduced when source listing became
  fallible.

### Known limitations

- RetroArch cheat **matching**, **installation**, and **rollback** are
  fully implemented and tested at the CLI/core level, but are **not**
  reachable from the GUI's Cheats & Mods workspace yet - only profile
  discovery and trusted catalogue retrieval are. The GUI states this
  explicitly rather than hiding the steps.
- Cache pin/unpin and prune controls exist at the CLI/core level but have
  no GUI surface yet.
- There is no general-purpose local or community cheat/mod import
  inspection pipeline yet. Local safety scanning is presented in the GUI
  as planned/unavailable, with no toggle that would pretend to change
  protection.
- Arbitrary or user-supplied cheat-source URLs are not accepted anywhere;
  only the fixed, reviewed trusted-source list can be fetched.
- Mod installation and emulator-specific mod adapters do not exist yet;
  the Mods section of the Cheats & Mods workspace is a labelled
  placeholder.
- Operation history in the GUI's History & Logs page remains in-memory
  for the current session; it is not yet persisted to disk.
- Settings remains read-only for backend-supported configuration;
  appearance/density and other GUI-only preferences are not yet editable,
  and there is no update-check mechanism.
- PCSX2's exact CRC matching remains deferred (requires a separately
  verified PCSX2 executable CRC, which ArchiveFS does not yet have), and
  there is no PCSX2 preview, installation, or rollback support.
- Dolphin's exact matching remains deferred (requires a separately verified
  Dolphin Game ID, which ArchiveFS does not yet have), there is no
  texture-pack, graphics-mod, resource-pack, or Riivolution-asset
  inspection, and there is no Dolphin installation or rollback support. A
  Nobara-specific manual QA run for the Dolphin adapter remains
  outstanding (validated on Ubuntu 24.04.4 LTS at merge time).
- Further emulator adapter expansion beyond RetroArch/PCSX2/Dolphin is
  paused for now - see [`ROADMAP.md`](ROADMAP.md#medium-term-plans).

## v0.4.3-alpha

### Added

- Multi-source management: `sources`, `sources scan-all`, `source add`,
  `source enable`, `source disable`, `source scan`, and `source remove`
  (with `--keep-catalogue`/`--remove-catalogue`), plus a redesigned GUI
  Sources page covering the same workflow.

## v0.4.2-alpha

### Added

- GUI duplicate review workflow, including a "select all visible" action for
  bulk-handling duplicate candidates.

## v0.4.1-alpha

### Added

- `library-remove-missing`: removes catalogue entries whose source file is
  gone, by exact id or path. It never deletes files - it only removes stale
  database rows.

## v0.4.0-alpha

### Added

- Platform detection provenance and scan summaries: the catalogue now
  records whether a platform came from the filename heuristic, the
  folder-alias fallback, or a manual override, and scans report a structured
  completion summary.

## v0.3.9-alpha

### Fixed

- GUI: an explicit float type on a focus-stroke width (a narrower, earlier
  instance of the same kind of ambiguous-literal issue fixed for Rust 1.97.1
  compatibility above).

## v0.3.8-alpha

### Added

- GUI: improved library table navigation and sorting.

## v0.3.7-alpha

### Fixed

- GUI: bulk archive selection made reliable.

## v0.3.6-alpha

### Changed

- Added an automated deployment smoke test (Nobara) to the project's CI
  tooling.

## v0.3.5-alpha

### Added

- `platform-alias-list`, `platform-alias-add`, and `platform-alias-remove`:
  persistent, user-defined folder-name-to-platform aliases.
- `--version` CLI output, aligned with the workspace version.

## v0.3.4-alpha

### Added

- An unknown-platform review workflow (`library-list --unknown-only`,
  `library-find --unknown-only`) for finding catalogue entries that need a
  manual platform assignment.

## v0.3.3-alpha

### Added

- `library-set-platform` and `library-clear-platform` (plus
  `-bulk` variants added in later releases): persistent manual platform
  assignments that outrank automatic detection.

## v0.3.2-alpha

### Fixed

- Scanner: nested archives inside N-Gage container files are skipped
  instead of being treated as separate top-level archives.

## v0.3.1-alpha

### Changed

- Improved platform detection using folder-name aliases as a fallback when
  the primary filename heuristic finds nothing.

## v0.3.0-alpha

### Added

- A persistent library database: a SQLite-backed catalogue
  (`archivefs-core::database`) that stores scanned archive records between
  runs, plus `library-status`, `library-scan`, `library-list`, and
  `library-find` CLI commands, and GUI integration that reads from the
  persistent catalogue instead of rescanning on every launch.
- Design documentation for the persistent library database.

Mount and unmount safety continued to read live filesystem and mount state
directly and were not made to depend on this new catalogue; see
[`docs/adr/0001-persistent-library-database.md`](docs/adr/0001-persistent-library-database.md).

## v0.2.3-alpha

### Fixed

- Config parser: `source_folders` arrays split across multiple lines are
  now accepted, not just single-line arrays.

## v0.2.2-alpha

### Added

- A safe Linux installer script (`install.sh`) that installs both binaries
  into `~/.local/bin`, sets up `~/.config/archivefs`, and never overwrites
  an existing config.

## v0.2.1-alpha

### Added

- Automated Linux release artifacts via GitHub Actions (the `release.yml`
  workflow, release tarballs, and `SHA256SUMS`).
- A release installation guide and an example configuration file
  (`config.toml.example`).
- MIT License.

### Documentation

- Updated GitHub issue templates.

## v0.2.0-alpha

### Added

- Desktop GUI: **Mount All**, a sequential bulk-mount workflow that reports per-archive outcomes and stops cleanly on failure
- Desktop GUI: **Unmount All**, the equivalent sequential bulk-unmount workflow, with optional cleanup of the archive's mount directory afterward
- Lazy-unmount recovery for mounts that are busy at unmount time, with a follow-up offer to remount once the previous mount has been released
- Activity panel in the GUI recording recent mount, unmount, and setup operations, with a Clear action
- First-run Setup flow and a startup Diagnostics report that check the config file, mount root, and required tools before archive actions are allowed
- `status --json` output, joining the existing `stats --json`, `info --json`, and `doctor --json`

### Changed

- README refreshed with a new project banner image and updated description

### Fixed / Safety

- The GUI now retains and can display the last known good snapshot when a background refresh fails, marking it stale instead of discarding it
- Mount and unmount actions are gated on a coherent config identity check (config path plus a SHA-256 digest of its contents), so actions are blocked if the on-disk config changed since the snapshot and diagnostics were last read

## v0.1.0-alpha

### Added

- Linux-first ArchiveScanner
- Read-only archive mounting
- JSON archive index
- File watcher
- Provider pipeline
- Duplicate detector framework
- Filename duplicate detector
- `doctor`
- `config-check`
- `stats`
- `info`
- `duplicates`
- `status`
- `watch`
- JSON output:
  - `stats --json`
  - `info --json`
  - `doctor --json`

### Quality

- GitHub Actions CI
- Clippy clean
- 59 unit tests
- Architecture documentation
- JSON API documentation
