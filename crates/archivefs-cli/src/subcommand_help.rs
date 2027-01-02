//! `emuwiz-cli <subcommand> --help`: print help, never run the subcommand.
//!
//! The command line is parsed by hand and most subcommands never looked for
//! a help flag, so `emuwiz-cli mount --help` mounted archives and
//! `emuwiz-cli library-scan --help` scanned. This module is the one central
//! check: it is consulted before any dispatch, and when `--help` or `-h`
//! appears among a subcommand's arguments (before a literal `--`) only help
//! is printed. The decision never depends on [`SUBCOMMANDS`]: an unknown
//! command with a help flag is not dispatched either.

use std::io::Write;

/// One registered subcommand: its name, a one-line description, and the
/// subcommand's own fuller usage text where it has one.
pub(crate) struct Subcommand {
    pub name: &'static str,
    pub summary: &'static str,
    pub detail: Option<&'static str>,
}

const fn brief(name: &'static str, summary: &'static str) -> Subcommand {
    Subcommand {
        name,
        summary,
        detail: None,
    }
}

const fn detailed(name: &'static str, summary: &'static str, detail: &'static str) -> Subcommand {
    Subcommand {
        name,
        summary,
        detail: Some(detail),
    }
}

/// Every subcommand the dispatcher knows. A test compares this with the
/// dispatcher's match arms, so adding a subcommand without a row fails.
pub(crate) const SUBCOMMANDS: &[Subcommand] = &[
    detailed(
        "emulators",
        "Read-only PATH candidates and managed emulator status.",
        crate::read_only_status::HELP,
    ),
    detailed(
        "activity",
        "Read-only unsettled or needs-attention operation receipts.",
        crate::read_only_status::HELP,
    ),
    detailed(
        "history",
        "Read-only operation receipts, including completed operations.",
        crate::read_only_status::HELP,
    ),
    detailed(
        "inspect",
        "Read-only view of what EmuWiz believes one file is, and why.",
        crate::inspect::USAGE,
    ),
    detailed(
        "diagnose-launch",
        "Explain why a launch failed from the evidence given (read-only).",
        crate::diagnose_launch::HELP,
    ),
    detailed(
        "launch-history",
        "List, show and manage EmuWiz's own launch diagnostics.",
        crate::launch_history::HELP,
    ),
    detailed(
        "play-history",
        "List, clear and switch EmuWiz's local record of the games it started.",
        crate::play_history::HELP,
    ),
    detailed(
        "gaming-mode",
        "Say by hand that somebody is playing: background work waits, and it ends by itself.",
        crate::gaming_mode::HELP,
    ),
    brief(
        "discovery",
        "Read-only native Discovery preparation: discovery preview-paths --request FILE --sha256 PIN [--database FILE] [--config FILE] --save FILE",
    ),
    brief("saves", "Headless, read-only saves and states reporting."),
    brief(
        "amiga-trainer-run",
        "Apply an Amiga trainer file to a running Amiberry: amiga-trainer-run --image <adf|ipf> --trainers <json> --socket <path> [--seconds N] [--amiga]",
    ),
    detailed(
        "memory-cards",
        "Read memory cards; creates only new files (backups, exports, new cards).",
        crate::memory_cards::USAGE,
    ),
    detailed(
        "cheat-finder",
        "Search a running game's memory in a scratch session.",
        crate::cheat_finder::USAGE,
    ),
    detailed(
        "recovery",
        "Why a game cannot start, and verified preparation of a playable copy.",
        crate::recovery::USAGE,
    ),
    detailed(
        "continuity",
        "Save snapshots and restore points (new files only).",
        crate::continuity::USAGE,
    ),
    detailed(
        "collection",
        "Explain library records whose file moved or is gone (read-only).",
        crate::collection::USAGE,
    ),
    brief(
        "media-set",
        "media-set <inspect|explain|plan> <paths...>: read-only optical/floppy/tape topology (JSON).",
    ),
    brief(
        "scan",
        "List supported archives from configured source folders.",
    ),
    brief("mount", "Mount scanned archives with ratarmount."),
    brief("mount-one", "Mount one archive by path or name."),
    brief("unmount", "Unmount EmuWiz mountpoints under mount_root."),
    brief("unmount-one", "Unmount one archive by path or name."),
    brief(
        "status",
        "Show archive paths, mount paths, and mount states (--json accepted).",
    ),
    brief(
        "stats",
        "Show archive library counts and sizes (--json accepted).",
    ),
    brief(
        "duplicates",
        "Show filename-based duplicate candidates (--json accepted).",
    ),
    brief(
        "info",
        "Show details for one archive by path or name (--json accepted).",
    ),
    brief(
        "doctor",
        "Check whether EmuWiz is ready to run; --findings for the read-only scan, --repair <action-id> --finding <finding-id> for one repair.",
    ),
    brief(
        "identity",
        "identity source romm <command>: use a local RomM server as an external identity source.",
    ),
    brief("config-check", "Validate EmuWiz configuration."),
    brief(
        "config-dir",
        "Print the configuration directory this build would use.",
    ),
    brief("data-dir", "Print the data directory this build would use."),
    brief(
        "cheats",
        "cheats source <bsfree|cheatbase> <command>: manage and browse optional cheat sources.",
    ),
    brief(
        "platform-artwork",
        "platform-artwork <status|import|import-folder|rescan|remove|open-folder>: local platform artwork overrides.",
    ),
    brief(
        "cheat-source",
        "cheat-source <list|info|enable|disable|set-priority>: registered cheat sources.",
    ),
    brief(
        "rom-organise",
        "Configure the master ROM root used by ROM organisation.",
    ),
    brief(
        "mame-normalise",
        "mame-normalise <preview|apply|verify|undo|recover>: MAME DAT normaliser.",
    ),
    brief(
        "mame",
        "Manual MAME evidence refresh and staging inventory/cleanup.",
    ),
    brief(
        "metadata",
        "metadata <status|priority|scrape|downloads|show|set|confirm|dismiss|...>: game details and artwork from your chosen providers.",
    ),
    brief(
        "repair",
        "repair <plan|apply>: whole-library repair planning.",
    ),
    detailed(
        "transform",
        "Plan, apply and undo file transformations.",
        TRANSFORM_USAGE,
    ),
    brief(
        "pcsx2-patch-preview",
        "Fetch and preview official PCSX2 patch metadata (read-only).",
    ),
    brief(
        "gamehacking-ps2-index-refresh",
        "Resume the cached public PS2 index crawl and rebuild its local catalogue.",
    ),
    brief(
        "gamehacking-gamecube-index-refresh",
        "Resume the cached public GameCube index crawl and rebuild its local catalogue.",
    ),
    brief(
        "gamehacking-wii-index-refresh",
        "Resume the cached public Wii index crawl.",
    ),
    brief(
        "game-identity-inspect",
        "game-identity-inspect --path <image> [--platform <name>] [--json]: read-only disc identity evidence.",
    ),
    brief(
        "gamehacking-wii-import-page",
        "Validate and import one saved Wii game page without network access.",
    ),
    brief(
        "gamehacking-gamecube-sysid-diagnostic",
        "Fetch one cached catalogue game's page and print its cheat-export form details.",
    ),
    brief(
        "gamehacking-gamecube-code-format-audit",
        "Fetch one cached catalogue game's cheat export and classify each cheat.",
    ),
    brief(
        "retroarch-environment",
        "Discover the local RetroArch environment (read-only).",
    ),
    brief(
        "retroarch-patch-preview",
        "Preview destinations and inventory existing RetroArch cheat/patch artifacts (read-only).",
    ),
    brief(
        "retroarch-cheat-catalogue",
        "Discover, match and preview staging destinations for an external cheat catalogue (read-only).",
    ),
    brief(
        "cheat-provider-coverage",
        "Audit Dolphin/RetroArch catalogue coverage for a bounded exact selection (read-only).",
    ),
    brief(
        "retroarch-cheat-install",
        "Install eligible RetroArch cheats; writes only with --cheat-destination-root and --yes.",
    ),
    brief(
        "retroarch-cheat-setup",
        "Guided RetroArch cheat profile discovery, preview, confirmation and installation.",
    ),
    brief(
        "retroarch-cheat-source-list",
        "List trusted cheat sources and local cache state without networking.",
    ),
    brief(
        "retroarch-cheat-source-fetch",
        "Fetch or reuse a validated immutable catalogue snapshot.",
    ),
    brief(
        "retroarch-cheat-source-inspect",
        "Inspect registry, provenance, cache integrity and setup usability (read-only).",
    ),
    brief(
        "retroarch-cheat-snapshot-list",
        "Inventory immutable cheat snapshots (read-only).",
    ),
    brief(
        "retroarch-cheat-snapshot-verify",
        "Verify snapshot manifests and file digests (read-only).",
    ),
    brief(
        "retroarch-cheat-snapshot-pin",
        "Protect one snapshot from pruning.",
    ),
    brief(
        "retroarch-cheat-snapshot-unpin",
        "Remove one snapshot's prune protection.",
    ),
    brief(
        "retroarch-cheat-cache-prune",
        "Preview conservative snapshot/staging cleanup; --yes is required to delete.",
    ),
    brief(
        "retroarch-cheat-history",
        "Inspect cheat-install journals (read-only).",
    ),
    brief(
        "retroarch-cheat-inspect",
        "Inspect one cheat-install journal and rollback safety (read-only).",
    ),
    brief(
        "retroarch-cheat-recover",
        "List RetroArch cheats an earlier EmuWiz replaced or misplaced; --yes adds them back.",
    ),
    brief(
        "retroarch-cheat-rollback",
        "Roll back one cheat-install journal; defaults to dry-run.",
    ),
    brief("index-build", "Build the JSON archive index."),
    brief("index-show", "Show a summary of the JSON archive index."),
    brief("index-find", "Find entries in the JSON archive index."),
    brief(
        "library-status",
        "Show the persistent library database's health and counts.",
    ),
    brief(
        "database-check",
        "Safely inspect database health (read-only; optional --json).",
    ),
    brief(
        "health",
        "Show catalogue archive health; no scan, mount or unmount.",
    ),
    brief(
        "library-scan",
        "Scan configured source folders into the library database.",
    ),
    brief(
        "database-recover-journal",
        "Copy-first recovery of a library database whose write was cut off; changes the database only with --apply --confirm.",
    ),
    brief(
        "rename-picture-preview",
        "Read-only: lists where the artwork and manuals of a rename in which games traded names lie, and where they belong; writes and fetches nothing.",
    ),
    brief(
        "playlist-repair-preview",
        "Read-only: lists, for each RetroArch playlist entry whose game file is gone, where the game went and how sure that is; changes no playlist and scans nothing.",
    ),
    brief(
        "playlist-repair-apply",
        "Re-points the ticked RetroArch playlist entries exactly as one preview showed (--fingerprint); keeps a copy of each list; refuses while RetroArch runs.",
    ),
    brief(
        "playlist-repair-undo",
        "Takes a playlist repair back: each list returns byte for byte from its copy.",
    ),
    brief(
        "rename-picture-repair",
        "Repairs those pictures and manuals exactly as one preview showed (--preview <fingerprint>), or takes it back (--undo); nothing is deleted.",
    ),
    brief(
        "library-upgrade",
        "Upgrade an older library database; without --confirm it only reports.",
    ),
    brief(
        "library-list",
        "List archives from the library database (no rescan).",
    ),
    brief(
        "library-find",
        "Search the library database by path or platform.",
    ),
    brief(
        "library-set-platform",
        "Manually assign an archive's platform.",
    ),
    brief(
        "library-clear-platform",
        "Clear a manual platform assignment.",
    ),
    brief(
        "library-set-platform-bulk",
        "Manually assign a platform to several archives at once.",
    ),
    brief(
        "library-clear-platform-bulk",
        "Clear manual platform assignments from several archives at once.",
    ),
    brief(
        "library-remove-missing",
        "Recheck freshness, then remove eligible missing records (never deletes files).",
    ),
    brief(
        "library-forget-missing",
        "Preview (default) or forget confirmed-missing entries; --with-proven-duplicates also old locations proven the same file; --with-removed-sources also absent, stateless records of removed source folders (never deletes files).",
    ),
    brief(
        "library-duplicates",
        "Preview byte-identical game files across the library (read-only; local files only; nothing is moved).",
    ),
    brief(
        "platform-alias-list",
        "List persistent custom folder-name platform aliases.",
    ),
    brief(
        "platform-alias-add",
        "Add a custom folder-name platform alias (applies on next scan).",
    ),
    brief(
        "platform-coverage",
        "Print the generated platform x format coverage matrix (read-only).",
    ),
    brief(
        "platform-detect",
        "Explain how platform detection sees one path, or --audit --root <dir> (read-only).",
    ),
    brief(
        "platform-alias-remove",
        "Remove a custom folder-name platform alias.",
    ),
    brief("clean", "Remove empty current EmuWiz mount directories."),
    brief("watch", "Watch source folders and refresh the JSON index."),
    brief(
        "sources",
        "List configured source folders; `sources scan-all` scans every enabled one.",
    ),
    brief(
        "source",
        "source <add|enable|disable|scan|remove>: manage one source folder.",
    ),
    brief(
        "view",
        "view <list|preview|apply|repair|remove>: Library Views and their managed symlinks.",
    ),
    brief(
        "dat",
        "dat <command>: inspect, validate and audit DAT catalogue files.",
    ),
    brief(
        R2_OPERATOR,
        "Explicit operator tool for compact recovery; not part of ordinary use.",
    ),
];

/// Dispatched in `main` ahead of the ordinary subcommands.
pub(crate) const R2_OPERATOR: &str = "--r2-operator";

#[cfg(target_os = "linux")]
const TRANSFORM_USAGE: &str = crate::transform::USAGE;
#[cfg(not(target_os = "linux"))]
const TRANSFORM_USAGE: &str = "transform is available on Linux only.";

/// What the central check decided for one command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HelpRequest {
    /// No help flag: dispatch as usual.
    None,
    /// Help for a registered subcommand; index into [`SUBCOMMANDS`].
    Subcommand(usize),
    /// A help flag after a command nobody registered. Not dispatched either.
    UnknownCommand,
}

/// Whether `--help` or `-h` appears among a subcommand's arguments. A literal
/// `--` ends the search: everything after it belongs to the subcommand, so a
/// file that is really called `--help` can still be named.
pub(crate) fn help_flag_present(args: &[String]) -> bool {
    args.iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
}

/// Commands in the command position that print and exit without reading
/// their arguments. They keep their existing behaviour.
fn is_top_level_print(command: &str) -> bool {
    matches!(command, "help" | "-h" | "--help" | "--version" | "-V")
}

pub(crate) fn find(command: &str) -> Option<usize> {
    SUBCOMMANDS.iter().position(|entry| entry.name == command)
}

/// The central decision. Pure: reads nothing but its arguments.
pub(crate) fn requested(command: &str, args: &[String]) -> HelpRequest {
    if is_top_level_print(command) || !help_flag_present(args) {
        return HelpRequest::None;
    }
    match find(command) {
        Some(index) => HelpRequest::Subcommand(index),
        None => HelpRequest::UnknownCommand,
    }
}

/// The help text for one registered subcommand.
pub(crate) fn text(entry: &Subcommand) -> String {
    let mut text = format!(
        "usage: emuwiz-cli [--verbose|-v] [--debug] {} [arguments]\n{}\n",
        entry.name, entry.summary
    );
    if let Some(detail) = entry.detail {
        text.push('\n');
        text.push_str(detail);
        text.push('\n');
    }
    text.push_str(
        "\nNothing was run: --help and -h only print this text. `emuwiz-cli help` lists every command.\n",
    );
    text
}

/// Writes without panicking: after the terminal closes, stdout fails with EIO.
pub(crate) fn write_text(out: &mut dyn Write, text: &str) {
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    /// The names matched by the dispatcher in `main.rs`, read from its source
    /// so a new match arm cannot be added without a row here.
    fn dispatcher_arms() -> Vec<String> {
        let source = include_str!("main.rs");
        let start = source
            .find("\nfn run(cli: CliArgs)")
            .expect("the dispatcher exists");
        let body = &source[start..];
        let end = body.find("\n}\n").expect("the dispatcher ends");
        let mut names = Vec::new();
        for line in body[..end].lines() {
            // Top-level arms are indented exactly eight spaces.
            let Some(arm) = line.strip_prefix("        \"") else {
                continue;
            };
            let Some((patterns, _)) = arm.split_once("=>") else {
                continue;
            };
            for pattern in format!("\"{patterns}").split('|') {
                let name = pattern.trim().trim_matches('"');
                assert!(!name.is_empty(), "unreadable match arm: {line}");
                names.push(name.to_string());
            }
        }
        names
    }

    #[test]
    fn every_dispatcher_arm_has_a_help_row_and_every_row_an_arm() {
        let mut arms = dispatcher_arms()
            .into_iter()
            .filter(|name| !is_top_level_print(name))
            .collect::<Vec<_>>();
        assert!(arms.len() > 80, "dispatcher arms not found: {arms:?}");
        arms.push(R2_OPERATOR.to_string());
        arms.sort();
        let mut rows = SUBCOMMANDS
            .iter()
            .map(|entry| entry.name.to_string())
            .collect::<Vec<_>>();
        rows.sort();
        assert_eq!(rows, arms);
        rows.dedup();
        assert_eq!(rows.len(), SUBCOMMANDS.len(), "duplicate help row");
    }

    #[test]
    fn a_help_flag_selects_help_for_every_subcommand() {
        for (index, entry) in SUBCOMMANDS.iter().enumerate() {
            for args in [
                &["--help"][..],
                &["-h"],
                &["--yes", "--confirm", "--help"],
                &["apply", "-h", "--confirm"],
                &["--help", "--", "file"],
            ] {
                assert_eq!(
                    requested(entry.name, &strings(args)),
                    HelpRequest::Subcommand(index),
                    "{} {args:?}",
                    entry.name
                );
            }
            let text = text(entry);
            assert!(text.contains(entry.name) && text.contains(entry.summary));
            assert!(text.contains("Nothing was run"));
        }
    }

    #[test]
    fn no_help_flag_or_one_after_double_dash_is_not_a_help_request() {
        for entry in SUBCOMMANDS {
            for args in [
                &[][..],
                &["--json"],
                &["help"],
                &["--", "--help"],
                &["remove", "--", "-h"],
                &["--helpful", "-hh", "h"],
            ] {
                assert_eq!(
                    requested(entry.name, &strings(args)),
                    HelpRequest::None,
                    "{} {args:?}",
                    entry.name
                );
            }
        }
    }

    #[test]
    fn an_unknown_command_with_a_help_flag_is_not_dispatched_either() {
        assert_eq!(
            requested("no-such-command", &strings(&["--help"])),
            HelpRequest::UnknownCommand
        );
        assert_eq!(
            requested("no-such-command", &strings(&["x"])),
            HelpRequest::None
        );
    }

    #[test]
    fn top_level_help_and_version_keep_their_behaviour() {
        for command in ["help", "-h", "--help", "--version", "-V"] {
            assert_eq!(requested(command, &strings(&["--help"])), HelpRequest::None);
        }
    }
}
