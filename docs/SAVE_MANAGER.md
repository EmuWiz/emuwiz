# Save Manager

Blue → Saves → **Save Manager** (also a button on Saves & States). Every PS1 and PS2
memory-card save and every DuckStation and PCSX2 save state, by game.

Core: `archivefs_core::save_library`. Page: `gui_v2/save_manager`.

## Where it looks

- Every DuckStation and PCSX2 install EmuWiz can find, all of them at once: native, Flatpak,
  remembered profiles, and portable ones found through the launcher (`portable.txt`,
  `portable.ini`). Each place is looked into only once it is known to be on local storage.
- In each, the folders that install's own settings name (`[MemoryCards] Directory`, `[Folders]
  SaveStates`, `MemoryCards`, `Savestates`). A default folder an install does not use is not read.
- RetroArch and RPCS3 PS1 cards, through the memory-card manager.
- Nothing else. There is no disk scan. An empty folder is an ordinary result.

## Which game a save belongs to

Strongest first. The page always says which one applies.

| Shown as | Evidence |
|---|---|
| Disc code matches | the library's game file has this disc code, verified by EmuWiz |
| Disc code checked | the person pressed "Check the disc" on this exact file |
| Emulator recorded this game file | DuckStation wrote this exact path into a save state |
| Linked by you | the person's own choice, removable |
| Suggested, not confirmed | RetroArch lists this disc code with that file, or its database names the code and a game has that name; not a match |
| Possible match by name | a name only; never counts as a match |

A game whose disc code is known to be a different one is never offered, also not by "Find the
game…", and a link to it no longer counts. Where a disc check and a verified code disagree about a file,
neither counts as a match. Saves without a disc code are never tied to a game. Links and disc checks are kept in
`<data>/save-manager/links.json`; a damaged file, or one that is not as it was read, is reported
and left alone.

### Storage of each copy

Every copy is judged and labelled on its own: **Local**, **Ratarmount / remote-backed** or
**Unknown storage**. The label comes from the kernel's mount table, following links, never from a
file or folder name, and classifying never looks at anything on remote storage. A path whose
storage is not connected, or a filesystem EmuWiz does not recognise (mergerfs, for example), is
unknown. Matched copies come first, then suggestions, each local before remote. With no local
copy the page says so.

Saves themselves are listed and read from **local storage only**. Every save folder (the one
RetroArch's `savefile_directory` names, the standard ones, DuckStation's, PCSX2's and RPCS3's),
and every item in it, is placed by the mount table first, as it is at that moment. Remote,
unrecognised or disconnected ones are not listed or read: the page names each with its storage
and the reason. A folder that is simply not there is not named, unless the person or a setting
chose it or a link leads to it. RetroArch's lists and settings and PCSX2's index are held to the same rule, and
backup, export, screenshots, opening a card and checking a backup look at the storage again
before reading; an original elsewhere is then reported as not compared. A folder that was
skipped, refused, empty or only an emulator's default still counts as one that nothing is
written into. A folder card with other storage mounted inside it is left alone. Copies are made on local storage only, EmuWiz's own folders included.

Nothing that looks at storage for this page runs on the window's own thread, not even to tell
where a file is. Work that takes more than ten seconds can be given up with "Stop waiting"; with
three such threads still not back, no more are started.

"Check the disc" names the one file it reads and where it is. It refuses if the file is not on
the storage that was shown. The result holds for that file only: a local result while the local
file is unchanged, a remote result until anything is mounted or unmounted or EmuWiz
closes (the kernel reuses mount ids, so the table alone does not show it is the same mount). A
`.cue` is refused before anything is read, and one checked by an earlier version counts for
nothing: its disc is in other files, and keeping track of those is not implemented.

Each check is read by a process of its own, stopped after 60 seconds, by "Cancel check", or when
EmuWiz closes; nothing is then confirmed. Up to four local checks and two others run at once, and
neither kind waits for the other. The kernel may not let go of a stopped reader while a FUSE
server holds its request: that reader is set aside, its slot is free at once, and it is reaped
when the storage answers or goes away. While three such readers remain, checks that are not local
are refused; local ones never are.

## What it writes

| Action | Result |
|---|---|
| Back up a card | `memory_card_manager::backup` (unchanged) |
| Back up a state or folder card | `<data>/save-backups/<time>-<name>/` with a SHA-256 record |
| Export one card save | `.mcs` (PS1) or `.psu` (PS2), read back, and the card read again |
| Export a state, copy a whole card | a plain copy |

Every copy is read back and compared, and the original is read again afterwards: if it changed
meanwhile, nothing is kept. Nothing is overwritten. A destination inside an emulator's save
folder is refused, also through a link. There is no import or rename here, and no save, state
or card is deleted. The one thing that can be deleted is a memory-card backup, in the Backups
list: **Delete…** asks "Delete this backup for good?" first, and for a protected backup
**Delete anyway…** shows what would be lost before it asks. The card itself is not changed.

### Restoring a whole card

A card's backup (PS1 raw, PS2 with or without ECC) is put back with **Restore…** (where the card
was) or **Restore to…** (a place the person chooses). Engine: `memory_card_manager::restore` on
the journalled guard in `memory_card_inventory::restore_guard`.

| At the place | What happens |
|---|---|
| A card of the same kind and size | backed up, then replaced |
| A damaged or cut short card, at its own place | backed up byte for byte, then replaced |
| A damaged card or another kind of file, elsewhere | refused |
| Nothing | the card is put there; a file that appears meanwhile is never overwritten |
| Not even the folder, at the card's own place | the folder is made again, only when confirmed |

The backup is checked against its SHA-256 and read as a card before anything is written. The page
shows the full path and what comes back and what goes. All of this is checked again at the moment
of writing, and the result is read back.

- **Closed emulators only.** Refused while any emulator that may hold the card runs, or when that
  cannot be told, and while any program has the card open. Undo is held to the same rule.
- **The right drive.** A backup records the mount point of the card and, on ext4, the filesystem's
  identity. A drive that is gone, or another one at that place, is refused, so an unmounted mount
  point is never written into. Where the identity cannot be told (another filesystem, or an older
  backup), the place has to be chosen with Restore to…, and no folder is made again.
- **Undo** returns the earlier card byte for byte, or the place to having none. A card changed
  since is kept. Folders that were made, and anything else put in them, are left alone.
- **Interrupted changes** are recovered from the journal, which never takes a card that was opened
  or changed since.

Known limits: folder cards, save states, DexDrive/VGS/`.vmp` cards and single saves are not
restored; an emulator EmuWiz does not know is noticed only by its having the card open.

## Before cheats

`save_library::pre_cheat` keeps a game's saves before cheats are switched on. It is the one
shared mechanism for this. The RetroArch cheat launch (Play with cheats) calls it through
`cheat_finder::play_protect` before RetroArch starts: this game's saves and states in the
launch's own save and state folders are kept first (and in the game's own folder when any
RetroArch settings file keeps saves or states beside the game), and if that fails the game is not started
with cheats (the page says why and offers Play without cheats). The Saves page shows and restores
what it keeps. Cheat Finder's own search sessions run on a private copy and never touch real
saves.

- Each save is kept as an ordinary save snapshot whose id starts with `pre-cheat-`. The Saves
  page marks it **Before cheats**, and its button reads **Restore pre-cheat save…**.
- Storage that is remote, or has other storage mounted inside it, is refused before the save is
  read. The emulator must be proved closed, under a kernel lease where possible. An unchanged
  save reuses the newest verified pre-cheat snapshot instead of being copied again.
- A restore goes through the reviewed single-file guard. The current save is backed up first,
  the write is atomic and read back, and a receipt makes it undoable from the Saves page.
- Nothing is restored automatically: progress made while playing, with or without cheats, stays
  saved. Pre-cheat snapshots are never pruned automatically.
- Save states are restored only through the compatibility levels below.
- A RetroArch save the same game wrote again after the session EmuWiz watched (a cheat run does
  this) stays tied to that game, so its pre-cheat snapshot stays listed and restorable. Its new
  bytes are never treated as witnessed.

## Save states

A save state is restored by the same single-file guard as a save (preview, verified backup of
the current state, atomic write, receipt, Undo), but first EmuWiz says how sure it is that the
state will load. It never certifies a state it cannot check.

| Level | When | What the page offers |
|---|---|---|
| Verified | EmuWiz recorded this exact state (by SHA-256) being written while it ran this same game, with the same RetroArch build and core file EmuWiz last started the game with, and neither has changed since | **Confirm restore** |
| Unknown | No record (a state made before EmuWiz recorded runs, or outside EmuWiz), a record for another game, no record of how EmuWiz last started the game, or RetroArch or the core updated since | **Try restore**, with a warning; the current state is backed up first and Undo puts it back |
| Known incompatible | Recorded with another emulator, or another core than the one EmuWiz last started the game with, or an FS-UAE state with files beside it that would also need restoring | Not written; the reason is shown and the state is kept |

- **Recording.** When a RetroArch run EmuWiz launched ends (Play, or Play with cheats), the
  build, the core file, the game's verified key and whether cheats were on are recorded for
  each of that game's states written during the run, in `<data>/state-origins/<sha256>.json`,
  and the build and core are kept as how EmuWiz last started that game
  (`state-origins/launches/<game key>.json`). Only states last changed between the launch and
  now are recorded; none if such states turn up in more than one folder, or if RetroArch or the
  core changed during the run. A state copied into the folder during play cannot be told apart
  from one RetroArch wrote. Hashing happens off the screen thread; a recording failure never
  affects the launch.
- **Discovery.** The Saves page also looks in RetroArch's own save-state folder as its settings
  name it, including per-core folders, numbered slots (`.state1`…) and automatic states
  (`.state.auto`).
- **Game association.** A state is tied to a game only through such a record. A file name is
  never evidence of identity.
- **Matched by filename.** An unrecorded RetroArch state whose name (without `.state`, a slot
  number or `.auto`) equals exactly one library game's file name (without its extension) is
  listed under that game as **Matched by filename**. When the state's folder has the same name
  as some matching games' folder (RetroArch's per-content-folder states), only those games
  count; more than one match leaves the state unmatched. **Choose game…** on the full list
  picks the game yourself, and **Forget my choice** undoes that; choices are kept in
  `<data>/state-associations.json`, separately from every identity record. A filename match or a choice is never verified
  identity: such a state is always **Unknown** (**Try restore**), and backups taken of it record
  no game identity, so neither a backup, a restore, Undo, a choice nor a reload can make it
  Verified.
- Not covered yet: states RetroArch keeps beside the game, Snes9x and FS-UAE folder-level
  restore.

## Licences

myMCpp, PSMemoryManager and MemcardRex are GPL-3.0, so none of their code is used; EmuWiz can
start them as separate programs (Memory cards page). DuckStation is CC-BY-NC-ND: only the layout
of its state header is used, none of its code. PCSX2's `GameIndex.yaml` is read from the
person's own install for names and is not shipped. `ruzstd` (MIT) was already in the tree.

## Not covered

- Saves inside a PCSX2 folder card are listed and backed up whole, not exported one by one.
- DuckStation states older than format 69 have no screenshot or game path shown.
- The screenshot of a PCSX2 state is shown; its contents are not unpacked. Screenshots are
  reduced to 320 pixels, and shown for the newest 48 states of the selected game only.
- The Memory cards page has its own search, which does not look at storage first.
- Other emulators: a new source only has to produce `SaveEntry` values.
