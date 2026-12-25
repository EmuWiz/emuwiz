# EmuWiz quickstart

> **Version note.** These instructions describe the current development
> version of EmuWiz (the workspace version is 0.10.2). The packaged-release
> workflow they rely on (the `.tar.xz` archive, `install.sh`, checksums and
> optional SBOM and signature) was added after the `v0.9.0` git tag of
> 2026-09-13, so file names below use `<version>`. Replace it with the version
> in the file name you downloaded.

EmuWiz is a local-first game-library tool. It catalogues the folders you
choose, checks game identity and launch prerequisites, and shows a preview
before it changes anything.

This is a Linux-only, pre-1.0 release. The download contains the application
only: no ROMs, BIOS or firmware files, saves or configuration.

## 1. Verify, extract and start

Keep the downloaded archive and its checksum file together, and check the
archive before you extract it:

```sh
sha256sum -c emuwiz-<version>-linux-x86_64.tar.xz.sha256
tar -xf emuwiz-<version>-linux-x86_64.tar.xz
cd emuwiz-<version>-linux-x86_64
./bin/emuwiz
```

`bin/emuwiz` is the EmuWiz application (the GUI v2 interface). `bin/emuwiz-cli`
is the command-line tool; `./bin/emuwiz-cli --version` prints its version. You
can run both straight from the extracted folder with no installation.

To install for your own user instead, run `./install.sh` from the extracted
folder. It needs no `sudo`, puts the programs in `~/.local/bin`, never touches
an existing configuration, and can be undone with `./install.sh --uninstall`.
Close EmuWiz before re-running it to upgrade. It verifies the release's
`SHA256SUMS` first and keeps the previous version of each upgraded program; if
an upgrade is interrupted, the next run prints the exact restore steps. Run
`./install.sh --help` for the options.

See [Verify a release](VERIFY_RELEASE.md) for the optional signature and
software-inventory (SBOM) checks.

## System requirements

- A Linux desktop with an X11 or Wayland session and a working graphics stack
  (OpenGL/EGL).
- Write access to your normal user config and data folders (XDG locations).
- Use the download whose file name matches your machine, for example
  `x86_64`. Do not assume an x86_64 download runs on another architecture.
- Windows and macOS are not supported by this release.

Some features use optional tools: `ratarmount`/FUSE, `7z`, `unrar`, a document
viewer, your emulators, Flatpak or AppImage emulators, RomM, and online DAT or
artwork services. A missing optional tool does not stop EmuWiz starting; the
related feature just reports what is missing.

## 2. Follow the first steps

On a fresh install EmuWiz opens on a **Welcome** page with one first step:
**Choose my games folder**. EmuWiz adds the folder and looks through it, then
shows what to do next. Adding a folder does not move or rename anything in it.

**Setup & Doctor** explains what is set up and what still needs attention, and
it is useful even with an empty library. Open it from the **Setup status** card
on **Home**. It shows five steps:

1. **Games folder**: the folder or folders that contain your games. EmuWiz
   builds its own catalogue from them and leaves your files alone.
2. **Emulators**: the emulators EmuWiz found and what they still need. Finding
   a program is not proof that a game will start.
3. **Game identification data**: the catalogues in **DAT Catalogues** that
   EmuWiz checks your games against.
4. **System software**: the BIOS or firmware an emulator needs. EmuWiz reports
   what it finds, but it does not download BIOS or firmware. Get those from a
   source you are allowed to use.
5. **Ready to play**: open a game in **Game Library** and press **Play**.
   EmuWiz re-checks the game, its files, the emulator and the required firmware
   first.

## 3. Find your way around

The sidebar has four groups:

- **Home**: **Home**, **What's New** and **Recently Played**.
- **Your collection**: **Game Library** to browse, search and open your games;
  **Identify Games** to check games against trusted catalogues; **Detect
  Systems** to work out which system each game belongs to; **Rename Games** to
  preview verified file names and rename, with Undo; **Organise Library** to
  arrange your collection into tidy folders; **Duplicates** for exact copies
  (extra copies go to a recoverable holding folder, never straight to
  deletion); **Game Collections**; **Library Views**, which show your library as
  folders of links without moving your games; and **Artwork**.
- **Play & customise**: **Emulators**, **Cheats Centre**, **Save Centre**,
  **Memory Cards**, **Mods & Patches**, **ROSETTA Museum**, **Research Centre**
  and **Graphics**.
- **Manage & maintain**: **DAT Catalogues**, **Storage**, **Import & Export**,
  **Repair & Recovery**, **History & Undo**, **Settings** and **All Tools**.

**All Tools** searches every tool and page, including those without a sidebar
entry of their own, such as **Emulator Setup**, **BIOS / Firmware** and **Tape
Inspector**.

Mr Wiz tips and plain-language messages explain results as you go. Technical
detail is kept under **Details** or **Why** sections.

## Organisation and linked libraries

EmuWiz keeps your original collection separate from any output library:

- **Rename** changes names in the folder you chose, so it changes your
  originals. Preview it first. It is journaled so it can be reviewed in
  **History & Undo**.
- **Move** changes where original files live. Treat it as a real filesystem
  change.
- **Linked library** makes a separate view using links. Originals are not moved
  or renamed, but the destination must be reachable by the program using it.
- **RomM**, **ES-DE** and **RetroDECK** outputs are separate, explicit
  workflows. They create links or published views; they do not rewrite your
  original files and do not change a RomM server.

Do not run an organisation action just to try a folder. Start with a source and
a read-only check.

## Converting a Wii U disc image

For a Wii U `.wud` or `.wux` file, open the game's **Game Details**, expand
**Disc & ROM evidence**, and use **Convert this disc image**. You preview the
result, confirm, and EmuWiz converts it in the background through a queue that
survives a restart. Your original file is never changed or overwritten, and the
result can be reviewed in **History & Undo**.

## Mods and cheats

In **Mods & Patches** or **Cheats Centre**, pick a game, look at the
compatibility notes and preview the proposed change. Apply it only when the preview shows the exact files and
action. Changes use the same history and rollback paths as other operations
where the emulator supports them. A mod that only matches by file name is never
treated as proof it fits your game.

## Saves & States

Keep these apart:

- a **game save** is data written by the game;
- a **memory card** is emulator storage that holds saves;
- a **savestate** is a snapshot of an emulator session;
- **system storage** is emulator configuration or virtual storage.

Savestates can depend on the emulator, its version and settings, so they are not
guaranteed to work after an emulator update or in a different emulator.

**Save Centre** in the sidebar lists your saves, and restoring is done in the
main window. On a game's **Saves & States** page, **Preview restore…** on a
snapshot shows what would change before anything is written, and a restore can
be undone afterwards. Memory cards are backed up and exported in **Memory
Cards**, and a card's backup is put back with **Restore…** in the **Save
Manager**. EmuWiz does not offer a universal save restore: save states can be
restored only for RetroArch, FS-UAE and Snes9x, and where a save cannot be
restored the page says so.

## MAME and arcade data

Arcade verification data can come from a DAT you import or from a MAME you
choose. Imported data works without an installed MAME, and EmuWiz marks it as
imported rather than official. Import it from **DAT Catalogues** under **Import
verification data**.

## If something is not ready

Trust the wording in **Repair & Recovery**, **Setup & Doctor** and **Emulator
Setup**. In particular:

- **BIOS needed** means get and add the required system software;
- **selected path missing** means reconnect the drive or choose the emulator
  again;
- **DAT path missing** means restore or reselect the DAT, not rescan blindly;
- an interrupted operation should be reviewed in **History & Undo** before you
  start another one.

Your files are not changed just because a check reports a problem.

Upgrading from an earlier version? Read [Upgrading](UPGRADING.md) first.
