# Mesen NES/FDS native launch status

Bounded implementation from origin/main `7f3d6d13ccc0132154844a9c461fff5ce6bd23be`.
The historical NES/FDS investigation was not repeated.

Blue connects the existing NES platform/content identity and launch planner to
read-only Mesen profile and FDS BIOS inspection. Inspection is asynchronous,
selection-bound and bounded. Since NATIVE-753 (2026-12-04, section "Blue Play
enabled for NES" below) a candidate whose version evidence, settings contract
and firmware are satisfied is launchable; any other candidate stays blocked with
its reason. The sections before that one are the historical record.
Recognized BIOS bytes do not authorize a launch or establish game runnability.

## Established upstream contract

Primary source inspected at SourMesen/Mesen2 commit
`b9fa69ddc6d0a331fb103fdb5eef6904305703c2`:

- [ConfigManager.cs](https://github.com/SourMesen/Mesen2/blob/b9fa69ddc6d0a331fb103fdb5eef6904305703c2/UI/Config/ConfigManager.cs):
  portable `settings.json` beside the executable takes precedence over the
  Linux application-data `Mesen2` profile. Arbitrary explicit profile roots
  are not automatically honored.
- [FirmwareTypeExtensions.cs](https://github.com/SourMesen/Mesen2/blob/b9fa69ddc6d0a331fb103fdb5eef6904305703c2/UI/Interop/FirmwareTypeExtensions.cs),
  [FirmwareHelper.h](https://github.com/SourMesen/Mesen2/blob/b9fa69ddc6d0a331fb103fdb5eef6904305703c2/Core/Shared/FirmwareHelper.h):
  FDS requires 8,192 BIOS bytes; inspection compares SHA256 against upstream's
  two accepted identities. `Firmware/disksys.rom` takes precedence over
  `Firmware/FdsBios.bin`. A same-sized unrecognized primary shadows the alternate.
  EmuWiz conservatively refuses unsafe/wrong-size primaries instead of falling
  through. Filenames and sizes alone never establish verification.
- [Fds.cpp](https://github.com/SourMesen/Mesen2/blob/b9fa69ddc6d0a331fb103fdb5eef6904305703c2/Core/NES/Mappers/FDS/Fds.cpp):
  `Nes.OverwriteOriginalRom=true` writes the original image. The command builder
  explicitly disables it and disables automatic sibling patches, alongside
  `--doNotSaveSettings`.
- [Program.cs](https://github.com/SourMesen/Mesen2/blob/b9fa69ddc6d0a331fb103fdb5eef6904305703c2/UI/Program.cs):
  startup selects the profile, loads configuration and initializes single-instance
  forwarding before generic CLI overrides. There is no safe early version probe
  in this contract. A probe can create/extract configuration/dependency files.

## Precise remaining blocker (historical, superseded by NATIVE-753 below)

Automatic discovery establishes a regular executable named `Mesen`, not its
supported Mesen 2 generation. It supplies no trusted version evidence.
Furthermore, syntactically valid JSON does not establish that Mesen's typed
configuration loader will accept it. For example, a `Nes` property containing
`42` can trigger fallback to defaults even when `Preferences.SingleInstance`
is explicitly false. Defaults can forward to a different running profile and
its unchecked BIOS directory. A late CLI override cannot fix that binding.

The core preflight therefore requires supplied Mesen 2 version evidence and
only accepts the currently certified compact settings schema:
`{"Preferences":{"SingleInstance":false}}`. This is a narrow backend contract,
not a recommendation to replace a user's settings. Rich production profiles
are refused without modifying them. Blue deliberately does not manufacture
version evidence or expose this backend as an executable native launch.

A future native integration needs an approved way to bind a supported executable
and its complete typed settings/instance behavior, using existing installation
selection infrastructure. A filename, a generic executable bit, JSON syntax or
BIOS presence cannot substitute for that contract. No executable probing,
firmware downloads, profile rewriting or game-media rewriting is implemented.

## Validation boundaries

Focused tests use temporary synthetic NES/FDS images, fake executable files that
are never run, and unrecognized BIOS bytes. They exercise structural and exact
identity gates, missing/unrecognized firmware, supported-version refusal,
configuration ambiguity, portable precedence and symlink refusal. No real BIOS
payload is embedded; no real emulator/game was launched. No production library,
database, ROM, BIOS, save, profile or running Blue installation was changed.

## Native dispatch follow-up: pinned release 2.1.1

Continued from `a258afb2852b357b88ad0663d866c1ce42958a05`, without reopening
historical identity work. Native dispatch remained disabled at that point (now
enabled; see "Blue Play enabled for NES"). This follow-up
establishes source contracts, but does **not** certify an installed executable
or supply the complete executable/profile binding needed to enable dispatch.

The official `2.1.1` tag resolves to
`137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1`, distinct from the development
commit inspected above. Official release metadata records the Linux x64 ZIP
SHA256 as `7a9947575cc198209f743fef83fb2b702b786ea705506bdf3f2aea01ab7c1ce9`.
This identifies the archive, **not** the installed `Mesen` executable or its
loaded native libraries. It must not be used as an executable hash or converted
into a trusted version string for an arbitrary executable discovered on PATH.
The candidate release is not yet an enabled supported Blue launch build.

Source contracts at that exact release:

- [Program.cs](https://github.com/SourMesen/Mesen2/blob/137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1/UI/Program.cs)
  chooses the profile, loads configuration and extracts dependencies before
  initializing single-instance behavior. There is no early side-effect-free
  version argument in this startup path.
- [CommandLineHelper.cs](https://github.com/SourMesen/Mesen2/blob/137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1/UI/Utilities/CommandLineHelper.cs)
  accepts an existing absolute media path and `--doNotSaveSettings`;
  [ConfigManager.cs](https://github.com/SourMesen/Mesen2/blob/137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1/UI/Config/ConfigManager.cs)
  supports the existing boolean safety overrides. These switches are not an
  early profile-selection, version, or single-instance bypass contract.
  Existing files are classified before switches, another reason the child
  working directory and argument interpretation need binding.
- Portable `settings.json` precedes Linux application-data `Mesen2` settings.
  [Configuration.Deserialize](https://github.com/SourMesen/Mesen2/blob/137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1/UI/Config/Configuration.cs)
  catches typed deserialization failures, attempts a settings backup and falls
  back to defaults. Valid JSON alone does not prove the selected settings took
  effect. The existing compact certified schema is not validation for complete
  saved user profiles, and must not be written over them.
- [SingleInstance.cs](https://github.com/SourMesen/Mesen2/blob/137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1/UI/Utilities/SingleInstance.cs)
  uses a profile `mesen.lock` for Linux NativeAOT and a global named mutex for
  other builds. Arguments use a fixed named pipe. Configuration determines
  forwarding before generic CLI overrides. A mere absence of a lock filename
  does not prove an instance is absent, and the lock behavior cannot establish
  which build was selected.
- [DependencyHelper.cs](https://github.com/SourMesen/Mesen2/blob/137ae7ce3bf3f539d007e2c4ef3cb3b6c97672a1/UI/Utilities/DependencyHelper.cs)
  extracts embedded dependencies into the profile, retains existing files when
  length and timestamp match, and suppresses extraction failures. Program's
  resolver loads profile `MesenCore.so`, `libSkiaSharp.so` and
  `libHarfBuzzSharp.so`. Thus a trusted executable alone does not bind the
  emulator core that will interpret media and safety settings.

Precise remaining prerequisites: trusted exact executable **and native payload**
identities for a pinned Linux release/acquisition path; validation that the
selected settings will load without fallback or unexpected folder overrides
(a proven strict subset is sufficient; arbitrary typed-schema recreation is
not required); build-specific instance conflict checks and immediate
pre-execution revalidation of that binding together with existing media/BIOS
readiness. None is supplied by the release ZIP digest, current discovery's
caller-supplied version output, or the current metadata-only process checks.
The source contract is available; the required trusted installed-build and
complete-profile contract is not established. Enabling the GUI hook now would
cross those unresolved gates.

No release binaries were downloaded or executed. Source packaging embeds
`Dependencies.zip`, including Satellaview `.bin` data; this task did not fetch
those payloads or treat emulator bundle acquisition as permission to download
firmware. No new launch arguments, profile rewrite, second resolver or
speculative dispatch implementation was added.

Focused existing-binary regressions were rerun with private HOME/XDG/TMP/PATH:
18 core and 2 Blue tests passed. This is a source-only documentation follow-up,
not a new native build or runtime emulator certification. Fresh source,
release metadata, binary hashes, logs and independent review are retained in
`/home/user/emuwiz-audit-ledger/2026-10-18-mesen-native-contract/`.

## Blue Play enabled for NES (issue #365, NATIVE-753, 2026-12-04)

Native Mesen 2 NES/FDS launch is now wired as an opt-in Blue route
(`launch_readiness_page/mesen.rs`, `StandaloneLaunchRequest::Mesen`). It never
takes over a working route: like Atari800 it is in the planner's
`OPT_IN_STANDALONE_ADAPTERS`, so Play uses it only when chosen or when it is
the sole ready route.

**Version evidence without running Mesen.** Running the official Linux x64
2.1.1 executable with `--version` in a scratch profile with no display was
measured: it extracted `MesenCore.so`, `libSkiaSharp.so`,
`libHarfBuzzSharp.so`, `MesenNesDB.txt` and Satellaview data into the profile
and then aborted with `XOpenDisplay failed`. A version probe is therefore not
safe. `launch::mesen_version::read_embedded_mesen_version` instead reads the
NativeAOT build's embedded assembly attributes (copyright naming Mesen's
author, `2.1.1`, `2.1.1+<commit>`) through the same descriptor pin as the
shared probe (`launch::version_probe`), in one hashing pass. Nothing is
executed or written. The result is labelled self-reported, bound to the
file's SHA-256 and metadata stamp, and kept in EmuWiz's own
`mesen_version_evidence.json` (config folder), never in Mesen's profile. It
is read automatically (never by running Mesen) for a discovered program with
no current entry, at readiness and at Play; the "Check Mesen version" button
is the manual retry. A read is remembered in memory per file identity, so an
unwritable record or a failed read never re-hashes the file on every refresh.
Readiness uses an entry only while the stamp matches, and the click-time
preflight requires the bytes to hash to the recorded SHA-256.

**Typed settings contract.** The one-key allowlist is replaced by
`mesen_nes::validate_mesen_settings`: a JSON object; `Preferences.SingleInstance`
exactly `false`; known sections with the types Mesen deserializes (sections
objects, `Version` text, `Preferences.Override*` booleans, `*Folder` text);
any firmware-folder key refused, because Mesen 2 reads firmware only from
`<profile>/Firmware` (`mesen_firmware_directory`), the folder the FDS BIOS
check inspects. Unrelated keys are ignored. Residual risk: EmuWiz does not
recreate Mesen's complete typed schema, so a nested value of the wrong type
could still make Mesen fall back to defaults, where Single instance is on. A
`--Preferences.SingleInstance=false` switch does not close that gap: Mesen
decides forwarding from its configuration before generic command-line
overrides apply (SingleInstance.cs at the 2.1.1 tag). The smallest robust
guard would be a private, per-launch `TMPDIR` (forwarding uses a pipe there,
so a defaulted instance could not reach another running Mesen); built in the
#773 review fix (below), where the session also sets Single instance off.

**Isolation, stated plainly (#773 review fix).** Play runs Mesen in a private,
disposable session made by Core's shared launch sandbox, as for Amiberry,
Atari800, Caprice32 and Hatari: scratch `HOME` and `XDG_*`, a private copy of
the game (`primary-00.nes`/`.fds`), and as Mesen's home
(`$XDG_CONFIG_HOME/Mesen2`) a reviewed copy of the person's `settings.json`
(folder overrides off, recent files dropped, Single instance off) plus a
bounded copy of the regular files in their Firmware folder; the FDS BIOS copy
is re-checked against the verified digest. `TMPDIR` is a short private folder
(at most 48 bytes, for .NET's socket path). Mesen never gets the original
game path or the person's profile. The configuration is temporary; the
game's progress is not: the session's settings turn on Mesen's own save-data
and save-state folder overrides and point them at one persistent folder per
game under EmuWiz's data folder (`mesen-saves/<SHA-256 of the game key>/Saves`
and `/SaveStates`, the same per-game model as Snes9x's `snes9x-saves`), so
Mesen writes battery saves and save states there directly and they stay
between launches (also after Stop or a crash, for whatever Mesen had written).
The first time a game is played, the person's own saves for it in their Mesen
profile (named after the game's file: `<stem>.sav`, `<stem>_<n>.mss`) are
copied in, read-only; a file already in EmuWiz's folder is never replaced.
Everything else Mesen writes (extracted libraries, screenshots) is discarded
with the session. Stop ends Mesen at once, so a battery save the game has not
written yet is lost; closing Mesen from its window keeps it. A
portable Mesen
(`settings.json` beside the program) ignores `HOME`/`XDG_*`, so it is refused
with a plain reason. Stop sends one SIGTERM through the owned process handle;
Mesen is started with `SDL_NO_SIGNAL_HANDLERS=1`, without which SDL turns
SIGTERM into a quit event Mesen 2.1.1 ignores (measured: exits in about a
second with it, still running after ten without). Limit: Mesen no longer sees
the game's original file name (the session copy is `primary-00.nes`), so
anything Mesen derives from the name (window title, any name-based region
guess) sees that name; its own game database still applies. FDS without a
verified BIOS stays a visible blocker.

**Real-binary status (2026-12-04): boots with EmuWiz's launch environment.**
Official Mesen 2.1.1 on this host (Ubuntu 24.04) aborts with `std::bad_cast`
as it loads its emulation core, in a scratch profile, with or without EmuWiz,
in the window and in the headless `--testrunner` alike. The backtrace (gdb,
scratch sandbox) is in a static initializer of `MesenCore.so`
(`_GLOBAL__sub_I_Base6502Assembler.cpp` compiling a `std::regex`, failing in
`use_facet<collate<char>>`) during `dlopen`. `MesenCore.so` links its own copy
of libstdc++ and exports those symbols; the system `libstdc++.so.6` is loaded
earlier only by ICU (`LD_DEBUG=files`: needed by `libicuuc.so.74`; Skia and
HarfBuzz do not need it), also with `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1`.
With the root-owned system `libstdc++.so.6` preloaded (`LD_PRELOAD`, no
profile file involved) the same build runs: the headless test runner emulated
300 frames of a No-Intro-verified NES cartridge and exited with the script's
code 42, and the windowed build showed the game's title screen under a
private Xvfb. `mesen_execution::mesen_launch_environment` therefore sets that
preload (only a root-owned, not group/world-writable system file; an existing
`LD_PRELOAD` is kept after it) and a short `TMPDIR` (.NET's single-instance
socket path is limited to 108 bytes) on the Mesen child only. Mesen's settings
contract accepts the complete wizard-written `settings.json` (with Single
instance off); EmuWiz never writes a partial one. Evidence:
`~/emuwiz-audit-ledger/2026-12-04-native753/acceptance/evidence/mesen-c-*`.
