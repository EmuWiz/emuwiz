# Launch support

EmuWiz does not provide a universal emulator frontend. It builds a launch
plan only after the game identity and content path are sufficiently verified,
checks the selected emulator profile and firmware state, and fails closed on
ambiguous or incomplete evidence.

## What the launch states mean

- **Launch supported** — EmuWiz can re-check the game and profile, build the
  command, and start the supported emulator process.
- **Ready/planned** — EmuWiz can identify a compatible target and show its
  readiness or command plan, but this target does not currently have the same
  native execution path.
- **Blocked** — required identity, media, profile, firmware, or safety
  evidence is missing or contradictory.

## Current execution targets

The current production launch code contains execution paths for selected
RetroArch, Dolphin, PCSX2, DuckStation, Flycast, MAME, PPSSPP, RPCS3,
ScummVM, xemu, and Xenia workflows. The exact platform and media coverage
varies by emulator. A listed emulator is not a promise that every game or
format for that emulator can launch.

PlayStation 4 is recognised conservatively from explicit PS4 folder names
and shared package candidates. shadPS4 installation evidence can be shown in
Emulator Setup, but PS4 PARAM.SFO identity validation, extracted-layout
verification, and shadPS4 launch planning are not yet implemented. EmuWiz
therefore must not present a PS4 item as verified or launchable solely because
it has a `.pkg`, `eboot.bin`, or `sce_sys` path.

The GUI exposes launch readiness and supported launch actions from the game
details workflow. The CLI and GUI use the shared launch planning and
identity evidence, but launch execution is currently primarily surfaced by
the desktop workflow.

## Safety boundaries

Before execution, EmuWiz re-inspects the relevant content, rediscovers the
emulator environment where required, rebuilds the plan and command, and
checks the remaining preconditions. It invokes a configured executable with
an argument vector rather than a shell command. It does not download firmware
or execute unverified content, and a launch does not modify emulator
configuration, with the one exception below.

### RetroArch settings changed during play

An ordinary RetroArch start runs on your own `retroarch.cfg`: RetroArch saves
what you change, as it always does, and EmuWiz writes nothing to that file.

When RetroArch is started with cheats (**Play with cheats**) or with a picture
style, it runs on a private copy of your `retroarch.cfg`, so that the launch's
own settings never reach your file. If your RetroArch saves its configuration
on exit (its default), EmuWiz then writes the settings you changed in
RetroArch's menu during play into your own `retroarch.cfg`, once that RetroArch
has closed:

- a backup of your file is made first, in EmuWiz's data folder;
- the launch's own settings, such as cheats, memory access and save folders,
  are never written;
- a setting your file changed meanwhile keeps its newer value, and the value
  from play is kept aside for you to choose;
- with **Play with cheats**, nothing is written when you have no
  `retroarch.cfg` yet. A picture-style start with no `retroarch.cfg` creates
  the file with the settings you changed, if RetroArch's settings folder
  exists, and never over a file that appeared meanwhile;
- a picture-style start whose `retroarch.cfg` has `#include` or `#reference`
  lines is not run on a copy: RetroArch is told not to save on exit for that
  start, so nothing you change during it is kept and nothing is written back.

RetroArch and selected standalone emulator paths may use direct loose media.
Archive-member, multi-disc, CHD, and other container layouts are supported
only where the relevant identity and input projection are implemented.

Through native RetroArch, Play can open a game inside an archive its emulator
cannot read. EmuWiz mounts the archive read-only in a private folder with
Ratarmount and releases it when the emulator closes; if EmuWiz closes first, a
later Play from an archive releases it. Nothing is unpacked and the archive is
never written. This covers one `.7z` game per archive on cartridge systems and
the ZX Spectrum (`.tap`, `.tzx`, `.z80`), and a `.zip` holding one complete
cue/bin disc on CD systems whose emulators do not take a `.zip` themselves (so
not PlayStation or PlayStation 2). For now each disc track must be 64 MiB or
smaller, a cautious limit rather than a compatibility finding: reading backwards
in a zipped track starts again at its beginning, which can pause a game. A larger
Saturn disc can be prepared as a verified copy from the game's own page instead.
A `.7z` whose file list is itself compressed, as most with several files are,
is not opened. It needs save folders outside the game's own folder. Floppy and
other writable disk images are not mounted, because games save into them.
Cheats and multi-disc play are not available this way.

Unusual ZIPs: a cartridge ZIP with data before or after it can be played. A zipped CD32 or
Saturn disc must have its directory exactly where its end record says; data before, after or
between its parts is refused, for direct play and for preparation alike, on any storage.

For the implementation reference, see the [launch module](../crates/archivefs-core/src/launch/mod.rs)
and [adapter support matrix](ADAPTER_SUPPORT_MATRIX.md).
