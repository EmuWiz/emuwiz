//! Operation status wording.
//!
//! How a completed scan and a database upgrade are phrased for the user.

use archivefs_core::{DatabaseUpgradeReport, ScanPersistSummary, ScummVmScanReport};

fn folder_names(paths: &[std::path::PathBuf]) -> String {
    let mut names: Vec<String> = paths
        .iter()
        .take(3)
        .map(|path| {
            path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        })
        .collect();
    if paths.len() > 3 {
        names.push(format!("and {} more", paths.len() - 3));
    }
    names.join(", ")
}

/// Plain-language lines about the ScummVM folder check in a scan: what was
/// found, what was deliberately left out and why. Empty when no scan ran.
pub(crate) fn scummvm_scan_lines(report: &ScummVmScanReport) -> Vec<String> {
    let mut lines = Vec::new();
    if report.sources_considered == 0 {
        return lines;
    }
    if !report.detector_available && report.errors.is_empty() {
        lines.push("ScummVM game folders: not checked, because ScummVM is not installed.".into());
        return lines;
    }
    if report.detector_available {
        let reuse = if report.cache_hits > 0 && report.detector_runs == 0 {
            " (nothing changed since the last check, so ScummVM was not asked again)"
        } else {
            ""
        };
        lines.push(format!(
            "ScummVM game folders: {} recognised{reuse}.",
            report.games_found
        ));
    }
    if !report.ambiguous.is_empty() {
        lines.push(format!(
            "Left out because ScummVM matched more than one game (EmuWiz will not guess): {}.",
            folder_names(&report.ambiguous)
        ));
    }
    if !report.rejected.is_empty() {
        lines.push(format!(
            "Left out because they did not pass EmuWiz's own folder check: {}.",
            folder_names(&report.rejected)
        ));
    }
    if !report.unknown_variants.is_empty() {
        lines.push(format!(
            "ScummVM only guessed these folders from file names (\"unknown game variant\"), so \
             they were not stored as ScummVM games; files inside them with a recognised \
             extension were catalogued on their own: {}.",
            folder_names(&report.unknown_variants)
        ));
    }
    if !report.marker_without_game.is_empty() {
        let names: Vec<String> = report
            .marker_without_game
            .iter()
            .map(|(path, id)| {
                format!(
                    "{} (marked {id})",
                    path.file_name().map_or_else(
                        || path.display().to_string(),
                        |n| n.to_string_lossy().into_owned()
                    )
                )
            })
            .collect();
        lines.push(format!(
            "ScummVM could not find a game in {} folder(s) marked as ScummVM games (data files \
             missing or a layout it does not support). They have no game row and nothing is \
             claimed about them: {}.",
            names.len(),
            names.join(", ")
        ));
    }
    if !report.damaged_games.is_empty() {
        lines.push(format!(
            "Damaged by an old copy that treated their files as text (listed; open one to see \
             whether it can still be played): {}.",
            folder_names(&report.damaged_games)
        ));
    }
    if !report.identical_copies.is_empty() {
        lines.push(format!(
            "Not added as separate games because each is a byte-for-byte copy of another folder \
             of the same ScummVM game (both folders are left untouched): {}.",
            report
                .identical_copies
                .iter()
                .map(|(copy, kept)| format!(
                    "{} (same as {})",
                    folder_names(std::slice::from_ref(copy)),
                    folder_names(std::slice::from_ref(kept))
                ))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    for (game, folders) in &report.same_game {
        lines.push(format!(
            "The same ScummVM game ({game}) was found in {} folders; each is kept and listed, \
             check whether one is a spare copy: {}.",
            folders.len(),
            folder_names(folders)
        ));
    }
    if !report.contained_media.is_empty() {
        lines.push(format!(
            "{} recognised game file(s) sit inside confirmed ScummVM game folders and were kept \
             as part of those games rather than listed separately.",
            report.contained_media.len()
        ));
    }
    for (source, error) in &report.errors {
        lines.push(format!(
            "ScummVM could not check {}: {error}.",
            source.display()
        ));
    }
    lines
}

pub(crate) fn format_scan_completion(summary: &ScanPersistSummary) -> String {
    format!(
        "Scan completed\nSeen: {}\nAdded: {}\nUpdated: {} (including {} restored)\nNewly missing: {}\nUnchanged: {}\n{}\nErrors: {}",
        summary.counts.archives_seen,
        summary.counts.archives_added,
        summary.counts.archives_updated,
        summary.counts.archives_restored,
        summary.counts.archives_missing,
        summary.counts.archives_unchanged,
        skipped_lines(&summary.counts),
        summary.counts.errors_count,
    ) + &archivefs_core::library_actions::palm_data_line(summary)
        .into_iter()
        .chain(archivefs_core::amiga_system_rom::scan_line(
            summary.amiga_system_roms,
        ))
        .map(|line| format!("\n{line}"))
        .collect::<String>()
        + &scummvm_scan_lines(&summary.scummvm)
            .into_iter()
            .map(|line| format!("\n{line}"))
            .collect::<String>()
}

/// Skipped-file lines of the scan report, one per reason, from the totals the
/// scan stored. A run without a stored breakdown says so, never inventing one.
fn skipped_lines(counts: &archivefs_core::ScanRunCounts) -> String {
    match counts.skip_reasons {
        Some(c) => format!(
            "Skipped unsupported format: {}\nSkipped unsupported variant: {}\nSkipped invalid content: {}\nSkipped ambiguous: {}\nRecognised duplicates (identical copies of catalogued ZIPs, not added twice): {}",
            c.unsupported_extension,
            c.unsupported_variant,
            c.invalid_content,
            c.ambiguous_platform,
            c.identical_copy,
        ),
        None => format!(
            "Skipped unsupported, invalid or alternate copies (breakdown not recorded): {}\nSkipped ambiguous: {}",
            counts.skipped_unsupported_extension, counts.skipped_ambiguous_platform,
        ),
    }
}

/// " (5 unsupported format, 3 recognised duplicates)" for the reasons that
/// occurred, or nothing when no breakdown was stored or nothing was skipped.
fn skipped_breakdown(counts: &archivefs_core::ScanRunCounts) -> String {
    let Some(c) = counts.skip_reasons else {
        return String::new();
    };
    let parts: Vec<String> = [
        (c.unsupported_extension, "unsupported format"),
        (c.unsupported_variant, "unsupported variant"),
        (c.invalid_content, "invalid content"),
        (c.ambiguous_platform, "ambiguous"),
        (c.identical_copy, "recognised duplicates"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, label)| format!("{count} {label}"))
    .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join(", "))
    }
}

pub(crate) fn format_scan_activity(summary: &ScanPersistSummary) -> String {
    format!(
        "Scan completed: seen {}, added {}, updated {} (including {} restored), newly missing {}, unchanged {}, skipped {}{}, errors {}.",
        summary.counts.archives_seen,
        summary.counts.archives_added,
        summary.counts.archives_updated,
        summary.counts.archives_restored,
        summary.counts.archives_missing,
        summary.counts.archives_unchanged,
        summary.counts.skipped_unsupported_extension + summary.counts.skipped_ambiguous_platform,
        skipped_breakdown(&summary.counts),
        summary.counts.errors_count,
    ) + &if summary.scummvm.detector_available {
        format!(
            " ScummVM game folders: {}{}.",
            summary.scummvm.games_found,
            match summary.scummvm.ambiguous.len() + summary.scummvm.rejected.len() {
                0 => String::new(),
                left_out => format!(" ({left_out} left out; see the scan details)"),
            }
        )
    } else {
        String::new()
    } + &format_nested_mounts(summary)
}

/// One sentence about archive mounts inside sources, when there are any.
fn format_nested_mounts(summary: &ScanPersistSummary) -> String {
    if summary.nested_mounts.is_empty() {
        return String::new();
    }
    let read: Vec<_> = summary
        .nested_mounts
        .iter()
        .filter(|mount| mount.state.indexed())
        .collect();
    let games: usize = read.iter().map(|mount| mount.archives).sum();
    let held = summary
        .nested_mounts
        .iter()
        .filter(|mount| !mount.state.reconciled())
        .count();
    format!(
        " Mounted archive folders: {} read ({games} games){}.",
        read.len(),
        match held {
            0 => String::new(),
            n => format!(", {n} not checked for missing games this scan (see the scan details)"),
        }
    )
}

pub(crate) fn format_database_upgrade_success(
    report: &DatabaseUpgradeReport,
    summary: &ScanPersistSummary,
) -> String {
    let migration_chain = report
        .applied_versions
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(" -> ");
    format!(
        "Library database upgraded safely from schema {} to schema {} using migrations {}. The \
         original database is recoverable from {}. {}",
        report.from_version,
        report.to_version,
        migration_chain,
        report.backup_path.display(),
        format_scan_activity(summary)
    )
}

#[cfg(test)]
mod scummvm_wording_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn folders_marked_as_games_but_not_found_are_named_with_their_marker() {
        let report = ScummVmScanReport {
            sources_considered: 1,
            detector_available: true,
            marker_without_game: vec![(PathBuf::from("/g/sword1"), "sword1".into())],
            ..ScummVmScanReport::default()
        };
        let text = scummvm_scan_lines(&report).join("\n");
        assert!(text.contains("could not find a game in 1 folder(s)"));
        assert!(text.contains("sword1 (marked sword1)"));
        assert!(text.contains("nothing is claimed"));
    }

    #[test]
    fn scan_lines_explain_found_left_out_and_unavailable() {
        assert!(scummvm_scan_lines(&ScummVmScanReport::default()).is_empty());
        let missing = ScummVmScanReport {
            sources_considered: 1,
            ..Default::default()
        };
        assert!(scummvm_scan_lines(&missing)[0].contains("not installed"));
        let report = ScummVmScanReport {
            sources_considered: 1,
            detector_available: true,
            games_found: 2,
            ambiguous: vec![PathBuf::from("/g/Mixed")],
            rejected: vec![PathBuf::from("/g/Odd")],
            unknown_variants: vec![PathBuf::from("/g/Tapes")],
            marker_without_game: vec![(PathBuf::from("/g/sword1"), "sword1".into())],
            damaged_games: vec![PathBuf::from("/g/kq2")],
            contained_media: vec![PathBuf::from("/g/Queen/bonus.gba")],
            identical_copies: vec![(PathBuf::from("/g/sq4"), PathBuf::from("/g/Space Quest 4"))],
            same_game: vec![(
                "sci:qfg1vga".into(),
                vec![
                    PathBuf::from("/g/qfg1"),
                    PathBuf::from("/g/Quest for Glory 1"),
                ],
            )],
            errors: vec![(PathBuf::from("/g"), "timed out".into())],
            cache_hits: 1,
            detector_runs: 0,
        };
        let text = scummvm_scan_lines(&report).join("\n");
        assert!(text.contains("sword1 (marked sword1)"), "{text}");
        assert!(text.contains("2 recognised"), "{text}");
        assert!(text.contains("was not asked again"));
        assert!(text.contains("more than one game") && text.contains("Mixed"));
        assert!(text.contains("own folder check") && text.contains("Odd"));
        assert!(text.contains("only guessed these folders") && text.contains("Tapes"));
        assert!(text.contains("treated their files as text") && text.contains("kq2"));
        assert!(text.contains("1 recognised game file(s) sit inside"));
        assert!(
            text.contains("byte-for-byte copy") && text.contains("sq4 (same as Space Quest 4)"),
            "{text}"
        );
        assert!(
            text.contains("same ScummVM game (sci:qfg1vga) was found in 2 folders")
                && text.contains("Quest for Glory 1"),
            "{text}"
        );
        assert!(text.contains("could not check /g: timed out"));
    }
}
