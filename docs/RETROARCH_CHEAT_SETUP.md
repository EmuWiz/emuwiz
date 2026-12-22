# Guided RetroArch Cheat Setup

`emuwiz-cli retroarch-cheat-setup <catalogue-path>` is the local entry point;
`emuwiz-cli retroarch-cheat-setup --source <source-id>` uses a validated trusted
snapshot. Both discover local
RetroArch profiles, resolves their configured cheat directories, matches the
catalogue against the existing EmuWiz library database, previews every
decision, and adds approved cheats to the files RetroArch reads.

The installer does not download a catalogue. The separate trusted-source layer
may retrieve and validate one before setup. Setup never modifies `retroarch.cfg`, enables cheats,
change playlists or cores, or touch game archives.

## Syntax and options

```console
emuwiz-cli retroarch-cheat-setup <catalogue-path> --core <core> [options]
emuwiz-cli retroarch-cheat-setup --source <source-id> --core <core> [options]
```

| Option | Meaning |
| --- | --- |
| `--profile <profile-id>` | Select one exact stable ID shown by setup. Display-name matching is not accepted. |
| `--dry-run` | Show the complete preview without prompting or writing. |
| `--yes` | Approve installation without the final confirmation prompt. |
| `--replace-different` | Accepted for older scripts and no longer needed: cheats are always added beside your own. |
| `--core <core>` | Required: the core you play these games with (its file name without `_libretro.so`). RetroArch finds a cheat file by itself only in the folder of the core that runs the game, so without it setup refuses. Only games of the systems the core plays get cheats. |
| `--json` | Emit only the versioned setup result on stdout. Without `--yes`, this is a successful no-write preview. |
| `--database <path>` | Read an explicit current-schema EmuWiz library database. |
| `--config <path>` | Restrict eligibility to a discovered profile using this exact RetroArch config path. It does not invent an installation around an arbitrary config. |
| `--source <source-id>` | Retrieve or reuse one compiled-in trusted source; mutually exclusive with the local path. |
| `--offline` | With `--source`, make no network request and require a valid cached snapshot. |
| `--force-refresh` | With `--source`, validate a new snapshot before replacing the current pointer. |
| `--expected-sha256 <hash>` | With `--source`, require this archive digest. |
| `--cache-root <path>` | Override the EmuWiz-owned source cache root. |
| `--max-download-bytes <bytes>` | Lower the built-in source download ceiling. |

Trusted-source preview provenance and cache behavior are documented in
[`RETROARCH_CHEAT_SOURCES.md`](RETROARCH_CHEAT_SOURCES.md). Local catalogue
behavior is unchanged.
Snapshot verification, external pins and deliberate pruning are documented in
[`RETROARCH_CHEAT_CACHE_MAINTENANCE.md`](RETROARCH_CHEAT_CACHE_MAINTENANCE.md);
setup never invokes maintenance automatically.

No destination, journal, backup, installation-type, or RetroArch config path
is needed normally. The destination comes from the selected profile's parsed
`cheat_database_path`. Journals and backups use the same default EmuWiz
data directory as `retroarch-cheat-install`; `--database` changes only the
read-only game-library input.

## Profile discovery and selection

Setup reuses `retroarch-environment` discovery for native, Flatpak user/system,
and verified distinct-config AppImage/portable profiles. An AppImage sharing
the native config remains part of the native logical profile rather than
appearing twice.

A profile is eligible only when its installation identity has adequate
executable or Flatpak evidence, its config is a readable complete UTF-8 file,
`cheat_database_path` resolves losslessly, and the existing destination-root
validator finds no traversal, wrong-type, or symlink hazard. A configured
missing cheat directory is allowed: preview does not create it, and the
installer creates only the necessary chain after approval.

One eligible profile is selected automatically and displayed. With several,
an interactive terminal shows type, scope, stable ID, config, and destination,
then requires a numbered choice. There is no default. `q`/`cancel` or
end-of-input cancels successfully.

`--dry-run`, `--json`, and redirected/non-terminal input never prompt. With
several profiles, pass the exact `--profile` ID. Unknown IDs and discovered but
ineligible IDs fail separately. When none are eligible, every discovery and
its blocker codes remain visible.

## Catalogue and database requirements

The local input accepts the same bounded, no-follow formats as the existing
catalogue and installer commands:

- a directory tree of RetroArch `.cht` files, with its immediate child
  directory used as the platform hint; or
- the existing bounded JSON manifest format.

Existing traversal, symlink, size/count, UTF-8, parser, platform, safe-name,
and duplicate-destination rules remain in force. There is no network access,
Git clone, update, or automatic catalogue search.

The database opens read-only and is never created, migrated, repaired, or
scanned by setup. A missing, inaccessible, outdated, or empty database fails
with a corrective hint. Setup does not add source folders or scan the
filesystem.

## Preview and confirmation

Setup shows RetroArch's folder for the core, and for each matched game the
cheat file, how many cheats would be added, which are there already, and any
left out because the file has a different cheat of that name. Only exact or
strong, complete, unambiguous matches are used.

Without `--yes`, an interactive run asks for the literal answer `yes` when
there is something to add. `--dry-run` never asks or writes. `--json` without
`--yes` is a `preview`.

```console
emuwiz-cli retroarch-cheat-setup ~/cheats --core genesis_plus_gx --dry-run
emuwiz-cli retroarch-cheat-setup ~/cheats --core genesis_plus_gx \
  --profile native-user-0123456789abcdef --yes
```

## Safety

- The folder's name is asked from the core itself, in an isolated process: the
  name can differ from the core's file name.
- Every cheat already in a file stays, with its on/off setting. A file that
  cannot be read with certainty is left as it is.
- Nothing is written unless RetroArch is known to be closed.
- Each game's file is backed up and is its own change, with its own Undo in
  EmuWiz's History, which also works after RetroArch has rewritten the file.
- Discovery and preview create nothing. RetroArch's settings, the catalogue,
  the database, games, playlists and cores are never changed.

## JSON result

`schema_version: 1`, `status` (`preview`, `applied` or `failed`), `core`,
`core_folder`, `warnings`, and `files`. Each file has `destination`, `added`,
`already_there`, `name_taken`, `kept`, `run_id` (for Undo) and `refused`. A run
that cannot start has the older failure shape with `errors` and `next_steps`.

## Using the cheats in RetroArch

1. Start the game with the same core.
2. If a cheat does not start by itself, open **Quick Menu**, then **Cheats**.
3. Switch it on and use **Apply Changes**.

## Bringing back cheats from before

EmuWiz versions before 2026-12-22 could replace a cheat file, or put cheats in
a folder named after the core's file, which RetroArch does not read.
`emuwiz-cli retroarch-cheat-recover` lists what EmuWiz still has of those and
changes nothing. With `--yes` they are added to the file RetroArch reads,
beside the cheats there now. The old files stay, and each addition has its own
Undo in History, where the same offer is made on screen.

## Limitations and troubleshooting

- **No RetroArch found:** launch an installed RetroArch once; ensure its
  executable or Flatpak metadata remains discoverable.
- **Multiple profiles:** use the intended exact `--profile` ID. Similar paths
  are never used to merge or guess.
- **Unresolved cheats directory:** set an absolute `cheat_database_path` in
  RetroArch. Empty values, relative syntax, aliases, and includes are not
  guessed or rewritten.
- **Missing database:** run the normal EmuWiz source/library scan. Setup
  never creates or migrates it.
- **No matches:** verify that the game is present and catalogue title/platform
  layout corresponds to it.
- **Weak matches:** add stronger local identity/platform evidence; `--yes`
  cannot promote weak evidence.
- **Flatpak paths:** user config normally lives below
  `~/.var/app/org.libretro.RetroArch/config/retroarch/`; native and Flatpak
  remain distinct profiles.
- **AppImage/portable ambiguity:** use a resolved RetroArch `-c/--config`
  launcher or AppImage portable config. Conflicting evidence is ineligible.
- **Unsupported layouts:** setup does not guess runtime defaults, arbitrary
  portable layouts, or an installation from a manually supplied unverified
  config alone.

No GUI is added in this milestone. The reusable core result and orchestration
models allow a future GUI to avoid parsing CLI text.
