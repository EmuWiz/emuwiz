//! `emuwiz-cli collection reconcile`: what happened to library records whose
//! file is not where the library last saw it.
//!
//! Read-only. It opens the library database read-only, lists the library
//! folders with metadata calls only, and never changes a record, a "file not
//! found" flag, a link or a game file. It writes nothing and keeps nothing
//! between runs.

use archivefs_core::collection_intelligence::{
    EvidenceClass, EvidenceTier, LinkGrade, Progress, ReconcileRequest, ReconciliationReport,
    RecordSet, reconcile,
};
use archivefs_core::dat::archive_mounts::{ArchiveMounts, StorageKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub(crate) const USAGE: &str = "\
emuwiz-cli collection reconcile [options]

Explains library records whose file is not at its recorded path: rows flagged
\"file not found\", rows that are not flagged but have no file, and rows removed
by Forget Missing. Also checks every symbolic link in the library folders.
Nothing is changed.

  --json                    the whole report as JSON (docs/json-api.md)
  --records                 include every record (JSON), or list them (text)
  --links                   include every link (JSON), or list broken ones (text)
  --class <level>           only records at this level: confirmed, strong,
                            metadata, weak, present, candidate, unresolved
  --limit <n>               at most n records or links in the text listing
  --verify-content          also read files that have an independently recorded
                            hash for their old path, to confirm their contents
  --forget-receipt <file>   also read this Forget Missing export (repeatable)
  --database <file>         read this library database instead of the usual one

A matching name, size and date is reported as a metadata match. It is not
proof that two files hold the same data.";

type Outcome = Result<(), Box<dyn std::error::Error>>;

fn absolute(path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn class_from(text: &str) -> Option<EvidenceClass> {
    EvidenceClass::ALL
        .into_iter()
        .find(|class| format!("{class:?}").eq_ignore_ascii_case(text))
}

pub fn run(args: Vec<String>) -> Outcome {
    let mut args = args.into_iter();
    let command = args.next();
    // Asking for help must only ever print help.
    if matches!(command.as_deref(), None | Some("--help" | "-h" | "help")) {
        println!("{USAGE}");
        return Ok(());
    }
    if command.as_deref() == Some("breakdown") {
        return breakdown(args.collect());
    }
    if command.as_deref() == Some("settle") {
        return settle(args.collect());
    }
    if command.as_deref() == Some("standings") {
        return standings(args.collect());
    }
    if command.as_deref() != Some("reconcile") {
        return Err(format!(
            "unknown collection command {:?}\n\n{USAGE}",
            command.unwrap_or_default()
        )
        .into());
    }
    let (mut json, mut records, mut links) = (false, false, false);
    let mut class = None;
    let mut limit = 40usize;
    let mut database = None;
    let mut verify = false;
    let mut receipts = Vec::new();
    while let Some(arg) = args.next() {
        let mut value = |what: &str| args.next().ok_or(format!("{arg} needs {what}"));
        match arg.as_str() {
            "--help" | "-h" | "help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "--json" => json = true,
            "--records" => records = true,
            "--links" => links = true,
            "--verify-content" => verify = true,
            "--class" => {
                let text = value("a level")?;
                class =
                    Some(class_from(&text).ok_or(format!("unknown level {text:?}\n\n{USAGE}"))?);
            }
            "--limit" => {
                limit = value("a number")?
                    .parse()
                    .map_err(|_| "--limit needs a number")?
            }
            "--forget-receipt" => receipts.push(absolute(&value("a file")?)),
            "--database" => database = Some(absolute(&value("a file")?)),
            other => return Err(format!("unknown option {other:?}\n\n{USAGE}").into()),
        }
    }
    let database = match database {
        Some(path) => path,
        None => archivefs_core::default_database_path()?,
    };
    let mut request = ReconcileRequest::new(database);
    request.forget_receipts = receipts;
    request.verify_content = verify;

    let cancel = AtomicBool::new(false);
    let mut last_phase = "";
    let mut report = reconcile(&request, &cancel, &mut |progress: Progress| {
        if !json && progress.phase != last_phase {
            last_phase = progress.phase;
            eprintln!("{}…", progress.phase);
        }
    })?;

    if json {
        if !records {
            report.records.clear();
        } else if let Some(class) = class {
            report.records.retain(|record| record.class == class);
        }
        if !links {
            report.link_findings.clear();
        }
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    print_report(&report, records, links, class, limit);
    Ok(())
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

fn print_report(
    report: &ReconciliationReport,
    records: bool,
    links: bool,
    class: Option<EvidenceClass>,
    limit: usize,
) {
    let m = &report.measures;
    println!("Library records (these counts are separate; do not add them together)");
    println!(
        "  rows in the library                    {}",
        m.rows_in_library
    );
    println!(
        "  file present exactly as recorded       {}",
        m.rows_present_as_recorded
    );
    println!(
        "  file present but changed since scanned {}",
        m.rows_present_but_changed
    );
    println!(
        "  game folders present                   {}",
        m.rows_present_folders
    );
    println!(
        "  flagged \"file not found\"               {}",
        m.rows_flagged_missing
    );
    println!(
        "  not flagged, but no file               {}",
        m.rows_absent_never_flagged
    );
    if m.rows_not_checked > 0 {
        println!(
            "  not checked (see the notes below)      {}",
            m.rows_not_checked
        );
    }
    if m.forgotten_records_not_checked > 0 {
        println!(
            "  removed earlier, not checked           {}",
            m.forgotten_records_not_checked
        );
    }
    println!(
        "  removed earlier by Forget Missing      {}",
        m.records_removed_by_forget_missing
    );
    println!(
        "  distinct files behind present rows     {} ({})",
        m.distinct_files_behind_present_rows,
        gib(m.bytes_of_distinct_present_files)
    );
    println!();
    println!(
        "What became of the {} records without a file at their path",
        m.records_examined
    );
    println!(
        "  {:<5} {:>9} {:>9} {:>9}  evidence",
        "", "flagged", "no flag", "forgotten"
    );
    for tier in EvidenceTier::ALL {
        let count = |set| {
            report
                .record_sets
                .get(&set)
                .and_then(|tiers| tiers.get(tier.code()))
                .map_or(0, |count| count.records)
        };
        let row = [
            count(RecordSet::FlaggedMissing),
            count(RecordSet::AbsentNeverFlagged),
            count(RecordSet::Forgotten),
        ];
        if row.iter().sum::<u64>() == 0 {
            continue;
        }
        println!(
            "  {:<5} {:>9} {:>9} {:>9}  {}: {}",
            tier.code(),
            row[0],
            row[1],
            row[2],
            tier.class().label(),
            tier.explanation()
        );
    }
    println!(
        "  tied to a file that exists now: {} records, {} distinct files",
        m.records_tied_to_a_file, m.distinct_files_reached
    );
    println!();
    let l = &report.links;
    println!("Symbolic links in the library folders (not library records)");
    println!(
        "  links {}, working {}, broken {}",
        l.total, l.resolve, l.broken
    );
    println!(
        "  broken because the storage is not there {}, because the file is gone {}",
        l.storage_unavailable, l.target_missing
    );
    if m.links_that_are_library_rows > 0 {
        println!(
            "  {} links are also library rows and are counted above as records, not twice",
            m.links_that_are_library_rows
        );
    }
    println!(
        "  broken: target identified {}, plausible candidate {}, unresolved {}",
        l.target_identified, l.plausible_candidate, l.unresolved
    );
    for group in l
        .groups
        .iter()
        .filter(|group| group.grade != LinkGrade::Resolves)
        .take(8)
    {
        println!(
            "    {:>6}  {} -> {}  ({}; {})",
            group.links,
            group.link_folder.display(),
            group.target_root.display(),
            group.grade.label(),
            group.cause.map_or("", |cause| cause.label())
        );
    }
    if report.content_check.requested {
        let c = &report.content_check;
        println!();
        println!(
            "Content check: {} compared, {} match, {} differ, {} not comparable ({} bytes read)",
            c.compared, c.matched, c.differed, c.not_comparable, c.bytes_read
        );
    }
    println!();
    let i = &report.inventory;
    println!(
        "Folders listed: {} entries in {} folders, in {} s",
        i.entries, i.directories_listed, i.seconds
    );
    for note in &report.notes {
        println!("Note: {note}");
    }
    if records {
        println!();
        let chosen: Vec<_> = report
            .records
            .iter()
            .filter(|record| class.is_none_or(|class| record.class == class))
            .collect();
        for record in chosen.iter().take(limit) {
            println!(
                "{} [{}] {}",
                record.code,
                record.class.label(),
                record.old_path.display()
            );
            if let Some(target) = &record.target {
                println!("    -> {}", target.display());
            }
            for line in &record.evidence {
                println!("    {line}");
            }
        }
        if chosen.len() > limit {
            println!(
                "… {} more (use --limit, or --json --records)",
                chosen.len() - limit
            );
        }
    }
    if links {
        println!();
        let broken: Vec<_> = report
            .link_findings
            .iter()
            .filter(|link| link.grade != LinkGrade::Resolves)
            .collect();
        for link in broken.iter().take(limit) {
            println!("{} {}", link.grade.label(), link.link.display());
            println!("    points at {}", link.resolved_target.display());
            if let Some(found) = &link.found {
                println!("    found     {}", found.display());
            }
        }
        if broken.len() > limit {
            println!(
                "… {} more (use --limit, or --json --links)",
                broken.len() - limit
            );
        }
    }
    println!();
    println!("Nothing was changed.");
}

pub(crate) const BREAKDOWN_USAGE: &str = "\
emuwiz-cli collection breakdown [--database <file>] [--rename <system>]...

Read-only. For every system: where the app's own count places each game, and,
for every saved verified result, whether the app still counts it as current
and if not, why (file changed, no proof, catalogue changed or not installed,
file unavailable). Looks at files with metadata calls only, as the count does;
reads no game content and changes nothing. Output: one JSON object per line.

  --rename <system>   also run the Rename page's own preview (catalogue names)
                      for every game of that system, and count what it would
                      do and why not (repeatable). Games in mounted
                      collections are counted as read-only; games on a network
                      or unknown storage are left out and counted.
  --carry-over        first do what the app's start does: move saved results
                      to renamed lists of the same content (reads no game).
                      WRITES the database given: use it on a copy only.";

/// `collection breakdown`: the app's own count, game by game, and the
/// saved-evidence judgement behind it.
fn breakdown(args: Vec<String>) -> Outcome {
    use std::collections::BTreeMap;
    let mut database = None;
    let mut rename_systems: Vec<String> = Vec::new();
    let mut carry_over = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" | "help" => {
                println!("{BREAKDOWN_USAGE}");
                return Ok(());
            }
            "--carry-over" => carry_over = true,
            "--rename" => rename_systems.push(args.next().ok_or("--rename needs a system")?),
            "--database" => {
                database = Some(absolute(&args.next().ok_or("--database needs a file")?))
            }
            other => return Err(format!("unknown option {other:?}\n\n{BREAKDOWN_USAGE}").into()),
        }
    }
    let database = match database {
        Some(path) => path,
        None => archivefs_core::default_database_path()?,
    };
    let catalogues = archivefs_core::dat::reaudit::ReauditCatalogues::load_default()?;
    let configured = catalogues.configured();
    println!(
        "{}",
        serde_json::json!({"kind": "catalogues", "configured": configured.len()})
    );
    if carry_over {
        // What the app's start does first: results whose list has the same
        // content under a new id move to it, unread. Writes the database
        // given, so only ever a copy.
        let report = archivefs_core::dat::reaudit::relink_saved_results(&database, &configured)?;
        println!(
            "{}",
            serde_json::json!({"kind": "carry_over", "relinked": report.relinked, "left": report.left(), "line": report.line()})
        );
    }

    // 1. Every saved verified result as the app judges it now.
    let db = archivefs_core::Database::open_read_only(&database)?;
    let mut judged: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut unknown_sources: BTreeMap<String, usize> = BTreeMap::new();
    for row in db.saved_dat_evidence_status(&configured)? {
        if row.saved_verdict != "verified_single_match" {
            continue;
        }
        let system = row.platform.clone().unwrap_or_default();
        *judged
            .entry((system, format!("{:?}", row.status)))
            .or_default() += 1;
        if !configured.contains_key(&row.dat_source_id) {
            *unknown_sources
                .entry(row.dat_source_id.clone())
                .or_default() += 1;
        }
    }
    drop(db);
    for ((system, status), games) in &judged {
        println!(
            "{}",
            serde_json::json!({"kind": "saved_verified", "system": system, "status": status, "rows": games})
        );
    }
    for (source, rows) in &unknown_sources {
        println!(
            "{}",
            serde_json::json!({"kind": "saved_verified_source_not_configured", "source": source, "rows": rows})
        );
    }

    // 2. The count the Identify page shows, per system.
    let mut per: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let counts = archivefs_core::dat::collection_counts::collection_counts_by_game(
        &database,
        catalogues.inputs(),
        &mut |_, system, one| {
            let Some(one) = one else { return };
            let row = per.entry(system.to_string()).or_default();
            let mut add = |name: &str, n: usize| {
                if n > 0 {
                    *row.entry(name.to_string()).or_default() += n;
                }
            };
            add("total", 1);
            add("verified", one.verified);
            add("verified_unconfirmed", one.verified_unconfirmed);
            add("checked_no_match", one.checked_no_match);
            add("checked_unsettled", one.checked_unsettled);
            add("needs_choice", one.needs_choice);
            add("file_moved", one.file_moved);
            add("needs_checking_again", one.needs_checking_again);
            add("ready_to_check", one.ready_to_check);
            add("tried_again_later", one.tried_again_later);
            add("arcade_sets_checked", one.arcade_sets_checked);
            add("identified_by_scummvm", one.identified_by_scummvm);
            add("unplaced", one.unplaced);
            for (wait, n) in &one.waiting {
                add(&format!("waiting_{wait:?}"), *n);
            }
            for (reason, n) in &one.unsettled_reasons {
                add(&format!("unsettled: {reason}"), *n);
            }
        },
    )?;
    for (system, row) in &per {
        println!(
            "{}",
            serde_json::json!({"kind": "count", "system": system, "parts": row})
        );
    }
    println!(
        "{}",
        serde_json::json!({"kind": "count_done", "catalogues_changed": counts.catalogues_changed})
    );
    if !rename_systems.is_empty() {
        rename_eligibility(&database, &configured, &rename_systems)?;
    }
    Ok(())
}

const SETTLE_USAGE: &str =
    "emuwiz-cli collection settle --database FILE --games FILE [--stall-seconds N]

Checks only the listed library games (one archive id per line) against
their systems' catalogues, as the automatic identification does, and saves
the results in FILE. Meant for a COPY of a library. Prints what each game
became, the time taken and the bytes read. Gives up when no file is read
for --stall-seconds (default 60).";

/// What the chosen games became, read from `database` after the run.
fn settled_states(
    database: &Path,
    games: &std::collections::BTreeSet<i64>,
) -> Result<std::collections::BTreeMap<i64, String>, Box<dyn std::error::Error>> {
    let db = archivefs_core::Database::open_read_only(database)?;
    let mut latest: std::collections::BTreeMap<i64, (String, String)> = Default::default();
    for attempt in db.dat_recheck_attempts()? {
        if games.contains(&attempt.archive_id) {
            let entry = latest
                .entry(attempt.archive_id)
                .or_insert_with(|| (String::new(), String::new()));
            if attempt.attempted_at >= entry.0 {
                *entry = (attempt.attempted_at, attempt.reason);
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    for id in games {
        let verified = db.library_dat_identities_for_item(*id)?.iter().any(|row| {
            matches!(
                row.verification_state,
                archivefs_core::dat::library_identity_summary::DatVerificationState::VerifiedSingleMatch { .. }
            )
        });
        let state = if verified {
            "verified".to_string()
        } else {
            match latest.get(id) {
                Some((_, reason)) => {
                    format!("note: {}", reason.chars().take(60).collect::<String>())
                }
                None => "no result".to_string(),
            }
        };
        out.insert(*id, state);
    }
    Ok(out)
}

/// `(rchar, read_bytes)` of this process: bytes asked for and bytes read
/// from storage.
fn own_reads() -> (u64, u64) {
    let text = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.trim().parse().ok())
            .unwrap_or(0)
    };
    (field("rchar:"), field("read_bytes:"))
}

fn settle(args: Vec<String>) -> Outcome {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let mut database = None;
    let mut games_file = None;
    let mut stall_seconds = 60u64;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" | "help" => {
                println!("{SETTLE_USAGE}");
                return Ok(());
            }
            "--database" => {
                database = Some(absolute(&args.next().ok_or("--database needs a file")?))
            }
            "--games" => games_file = Some(absolute(&args.next().ok_or("--games needs a file")?)),
            "--stall-seconds" => {
                stall_seconds = args
                    .next()
                    .ok_or("--stall-seconds needs a number")?
                    .parse()?
            }
            other => return Err(format!("unknown option {other:?}\n\n{SETTLE_USAGE}").into()),
        }
    }
    // Never the default library: only a file named on purpose.
    let database = database.ok_or("--database is required (a copy of a library)")?;
    let games: std::collections::BTreeSet<i64> =
        std::fs::read_to_string(games_file.ok_or("--games is required")?)?
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect();
    let catalogues = archivefs_core::dat::reaudit::ReauditCatalogues::load_default()?;
    let configured = catalogues.configured();
    let trusted = archivefs_core::Config::load_default()
        .ok()
        .as_ref()
        .map(archivefs_core::safe_read::TrustedRoots::from_config)
        .unwrap_or_else(archivefs_core::safe_read::TrustedRoots::none);
    let before = settled_states(&database, &games)?;
    let began = std::time::Instant::now();
    let reads_before = own_reads();
    let first = archivefs_core::dat::reaudit::plan_first_matching_in(
        &database,
        &configured,
        &|platform| catalogues.for_platform(platform),
        &|id| catalogues.resolve_in(&configured, id),
        archivefs_core::dat::reaudit::FirstMatchScope {
            games: Some(&games),
            ..Default::default()
        },
    )?;
    let planned = first.plan.games();
    let planning = began.elapsed();
    // Why each asked game was or was not planned, before anything is read.
    let waiting: Vec<serde_json::Value> = first
        .waiting
        .iter()
        .map(|w| serde_json::json!({"system": w.platform, "wait": format!("{:?}", w.wait), "games": w.games}))
        .collect();
    println!(
        "{}",
        serde_json::json!({
            "kind": "plan",
            "planned": first.plan.games(),
            "waiting": waiting,
            "already_checked": first.already_checked,
            "not_listed": first.not_listed,
            "old_locations": first.old_locations,
            "settled_before": first.settled_before.len(),
            "retry_later": first.retry_later.len(),
            "retry_due": first.retry.len() - first.settled_before.len() - first.retry_later.len(),
            "checked_before_catalogues_changed": first.checked_before_catalogues_changed.len(),
            "not_eligible": format!("{:?}", first.not_eligible),
        })
    );
    // A read that stalls stops the run between files.
    let cancel = Arc::new(AtomicBool::new(false));
    let last = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let (cancel, last, done) = (cancel.clone(), last.clone(), done.clone());
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while !done.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let now = start.elapsed().as_secs();
                if now.saturating_sub(last.load(Ordering::Relaxed)) > stall_seconds {
                    eprintln!("no progress for {stall_seconds} s: stopping");
                    cancel.store(true, Ordering::Relaxed);
                    return;
                }
            }
        })
    };
    let start = std::time::Instant::now();
    let report = archivefs_core::dat::reaudit::run_reaudit(
        &database,
        &first.plan,
        &|id| catalogues.resolve_in(&configured, id),
        &trusted,
        &cancel,
        archivefs_core::dat::reaudit::ReauditLimits::default(),
        &|_| last.store(start.elapsed().as_secs(), Ordering::Relaxed),
    );
    done.store(true, Ordering::Relaxed);
    let _ = watchdog.join();
    let report = report?;
    let reads = own_reads();
    let after = settled_states(&database, &games)?;
    let mut moves: std::collections::BTreeMap<(String, String), usize> = Default::default();
    for (id, now) in &after {
        let was = before.get(id).cloned().unwrap_or_default();
        *moves.entry((was, now.clone())).or_default() += 1;
    }
    for ((was, now), games) in &moves {
        println!(
            "{}",
            serde_json::json!({"kind": "moved", "from": was, "to": now, "games": games})
        );
    }
    println!(
        "{}",
        serde_json::json!({
            "kind": "settle_done",
            "asked": games.len(),
            "planned": planned,
            "verified": report.verified,
            "no_match": report.no_match,
            "ambiguous": report.ambiguous,
            "saved": report.saved,
            "stopped": report.stopped.is_some() || cancel.load(Ordering::Relaxed),
            "planning_seconds": planning.as_secs_f64(),
            "total_seconds": began.elapsed().as_secs_f64(),
            "bytes_asked": reads.0 - reads_before.0,
            "bytes_from_storage": reads.1 - reads_before.1,
        })
    );
    Ok(())
}

/// Where a game's file lies when its own entry is a link. Only the links are
/// read, never what they lead to, so a drive that does not answer holds
/// nothing up; a linked folder above the file is not followed.
fn where_it_lies(path: &Path) -> PathBuf {
    let mut at = path.to_path_buf();
    for _ in 0..8 {
        let Ok(to) = std::fs::read_link(&at) else {
            break;
        };
        at = match at.parent() {
            Some(folder) => folder.join(to),
            None => to,
        };
    }
    at
}

/// Why a game's storage is left out of the table, or `None` when it is asked
/// like any other. A game inside a mounted collection is asked too: it is then
/// counted as read-only, not skipped. What is on a network or unknown storage
/// is never read for a count.
fn storage_left_out(kind: StorageKind) -> Option<&'static str> {
    match kind {
        StorageKind::LocalDisk | StorageKind::ArchiveCollection { .. } | StorageKind::NotKnown => {
            None
        }
        StorageKind::Network => Some("on a network"),
        StorageKind::OtherFuse => Some("storage that does not say what is behind it"),
    }
}

/// The Rename page's own preview, per system: how many games it would
/// rename, leave as they are, and why it would not rename the rest.
fn rename_eligibility(
    database: &Path,
    configured: &std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
    systems: &[String],
) -> Outcome {
    use archivefs_core::dat::rom_organisation::{game_rename, name_sources};
    use std::collections::BTreeMap;
    let db = archivefs_core::Database::open_read_only(database)?;
    let mounts = ArchiveMounts::load();
    let archives = db.load_archives()?;
    let saves = game_rename::RetroArchSaveLocations::discover();
    for system in systems {
        let mut left_out: BTreeMap<&'static str, usize> = BTreeMap::new();
        let games: Vec<name_sources::RuleGame> = archives
            .iter()
            .filter(|game| game.last_verified_missing_at.is_none())
            .filter(|game| game.platform.as_deref() == Some(system.as_str()))
            .filter(|game| {
                let why = storage_left_out(mounts.kind(&where_it_lies(&game.absolute_path)));
                if let Some(why) = why {
                    *left_out.entry(why).or_default() += 1;
                }
                why.is_none()
            })
            .map(|game| name_sources::RuleGame {
                path: game.absolute_path.clone(),
                title: game.display_name.clone(),
                platform: system.clone(),
            })
            .collect();
        let control = name_sources::PreviewControl {
            collection_mounts: mounts.clone(),
            ..Default::default()
        };
        let mut outcome: BTreeMap<String, usize> = BTreeMap::new();
        // For a game whose new name is taken: what is at that name, by counts
        // only (never a name). Read-only.
        let mut taken_by: BTreeMap<&'static str, usize> = BTreeMap::new();
        // The same groups the Rename Games page counts (owner 2027-01-01).
        let mut groups: BTreeMap<&'static str, usize> = BTreeMap::new();
        let started = std::time::Instant::now();
        name_sources::preview_by_rule_streaming(
            &db,
            &games,
            &name_sources::NameSource::Catalogue,
            &Default::default(),
            configured,
            1,
            &saves,
            false,
            Some(&control),
            &mut |rows| {
                for row in rows {
                    *groups.entry(group_name(row.group())).or_default() += 1;
                    if matches!(
                        row.refusal,
                        Some(game_rename::RefusalKind::Conflict(
                            archivefs_core::dat::rom_organisation::model::ConflictKind::DestinationExists
                        ))
                    ) && let Some(proposed) = &row.proposed
                    {
                        *taken_by
                            .entry(what_holds_the_name(&row.source, &proposed.stem))
                            .or_default() += 1;
                    }
                    let key = match &row.preview {
                        Ok(_) => "ready to rename".to_string(),
                        Err(_) if row.refusal == Some(game_rename::RefusalKind::ExtraCopy) => {
                            "extra copy of a game already named correctly: left as it is"
                                .to_string()
                        }
                        Err(why) if why == name_sources::NAME_UNCHANGED => {
                            "already named".to_string()
                        }
                        Err(why) => {
                            let short: String = why.chars().take(140).collect();
                            format!("not offered: {short}")
                        }
                    };
                    *outcome.entry(key).or_default() += 1;
                }
            },
        );
        println!(
            "{}",
            serde_json::json!({
                "kind": "rename",
                "system": system,
                "games": games.len(),
                "left_out_by_storage": left_out,
                "seconds": started.elapsed().as_secs(),
                "outcome": outcome,
                "groups": groups,
                "name_taken_by": taken_by,
            })
        );
    }
    Ok(())
}

/// The Rename Games page's own word for a group, as a stable key.
fn group_name(
    group: archivefs_core::dat::rom_organisation::name_sources::RenameGroup,
) -> &'static str {
    use archivefs_core::dat::rom_organisation::name_sources::RenameGroup;
    match group {
        RenameGroup::Ready => "ready",
        RenameGroup::LeftAsIs => "left as it is",
        RenameGroup::NotCheckedYet => "not checked yet",
        RenameGroup::CannotRenameHere => "cannot be renamed on disk here",
        RenameGroup::TitleOnly => "title only",
        RenameGroup::CheckedNoMatch => "checked, no catalogue match",
        RenameGroup::NeedsDecision => "needs your decision",
    }
}

/// Reads until `buffer` is full or the file ends: how many bytes it got.
fn fill(file: &mut std::fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
    use std::io::Read;
    let mut got = 0;
    while got < buffer.len() {
        match file.read(&mut buffer[got..])? {
            0 => break,
            n => got += n,
        }
    }
    Ok(got)
}

/// What holds the new name of a game whose rename would be refused because
/// the name is taken: a file with the same bytes (a second copy), another
/// file, or something that cannot be compared. Reads only; the answer is a
/// category, never a name.
fn what_holds_the_name(source: &Path, stem: &str) -> &'static str {
    const LARGEST: u64 = 256 * 1024 * 1024;
    let mut name = std::ffi::OsString::from(stem);
    if let Some(extension) = source.extension() {
        name.push(".");
        name.push(extension);
    }
    let there = source.with_file_name(name);
    let (Ok(a), Ok(b)) = (std::fs::metadata(source), std::fs::metadata(&there)) else {
        return "cannot be read";
    };
    if !a.is_file() || !b.is_file() {
        return "is not a file";
    }
    if a.len() != b.len() {
        return "another file (different size)";
    }
    if a.len() > LARGEST {
        return "too large to compare";
    }
    let (Ok(mut x), Ok(mut y)) = (std::fs::File::open(source), std::fs::File::open(&there)) else {
        return "cannot be read";
    };
    let (mut left, mut right) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let (Ok(n), Ok(m)) = (fill(&mut x, &mut left), fill(&mut y, &mut right)) else {
            return "cannot be read";
        };
        if n != m || left[..n] != right[..m] {
            return "another file (same size, different bytes)";
        }
        if n == 0 {
            return "a copy with the same bytes";
        }
    }
}

const STANDINGS_USAGE: &str = "emuwiz-cli collection standings --database FILE [--times N]

Works out which records of the library at FILE are current games, missing,
unavailable or history, N times in a row (default 3), as every page does.
Prints how many of each, the time each call took and how many folder looks it
took: after the first call, a call with nothing changed takes none. Then
one background pass (the look for changes made outside EmuWiz) and its cost. Meant for
a COPY of a library; nothing is written.";

/// Measures the shared record classification on a library copy.
fn standings(args: Vec<String>) -> Outcome {
    use archivefs_core::record_standing::{self, RecordStanding};
    let mut database = None;
    let mut times = 3usize;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" | "help" => {
                println!("{STANDINGS_USAGE}");
                return Ok(());
            }
            "--database" => {
                database = Some(absolute(&args.next().ok_or("--database needs a file")?))
            }
            "--times" => times = args.next().ok_or("--times needs a number")?.parse()?,
            other => return Err(format!("unknown option {other:?}\n\n{STANDINGS_USAGE}").into()),
        }
    }
    let database = database.ok_or("--database is required (a copy of a library)")?;
    let db = archivefs_core::Database::open_read_only(&database)?;
    let began = std::time::Instant::now();
    let archives = db.load_archives()?;
    let loaded = began.elapsed();
    for call in 1..=times.max(1) {
        let looks_before = record_standing::folder_looks_taken();
        let at = std::time::Instant::now();
        let standings = record_standing::library_record_standings(&db, &database, &archives)?;
        let seconds = at.elapsed().as_secs_f64();
        let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
        for standing in standings.values() {
            let label = match standing {
                RecordStanding::Current => "current".to_string(),
                RecordStanding::Missing => "missing".to_string(),
                RecordStanding::Unavailable { removed_folder } => {
                    format!("unavailable (removed folder: {removed_folder})")
                }
                RecordStanding::Obsolete(why) => format!("history: {why:?}"),
            };
            *counts.entry(label).or_default() += 1;
        }
        println!(
            "{}",
            serde_json::json!({
                "kind": "standings",
                "call": call,
                "records": archives.len(),
                "load_seconds": loaded.as_secs_f64(),
                "seconds": seconds,
                "folder_looks": record_standing::folder_looks_taken() - looks_before,
                "counts": counts,
            })
        );
    }
    // Then one background pass, as the program runs it every few minutes.
    let looks_before = record_standing::folder_looks_taken();
    let at = std::time::Instant::now();
    let pass = record_standing::refresh_external_changes();
    println!(
        "{}",
        serde_json::json!({
            "kind": "background_pass",
            "seconds": at.elapsed().as_secs_f64(),
            "folder_looks": record_standing::folder_looks_taken() - looks_before,
            "looked": pass.looked,
            "changed": pass.changed,
            "did_not_answer": pass.silent,
        })
    );
    Ok(())
}

#[cfg(test)]
mod storage_tests {
    use super::*;

    #[test]
    fn collections_and_local_disks_are_asked_and_only_network_or_unknown_is_left_out() {
        for asked in [
            StorageKind::LocalDisk,
            StorageKind::NotKnown,
            StorageKind::ArchiveCollection { local: true },
            StorageKind::ArchiveCollection { local: false },
        ] {
            assert_eq!(storage_left_out(asked), None, "{asked:?}");
        }
        assert!(storage_left_out(StorageKind::Network).is_some());
        assert!(storage_left_out(StorageKind::OtherFuse).is_some());
    }

    #[test]
    fn a_link_is_judged_by_where_it_leads_and_a_ring_of_links_ends() {
        let dir = tempfile::tempdir().expect("folder");
        let link = dir.path().join("game.zip");
        std::os::unix::fs::symlink("/not/there/game.zip", &link).expect("link");
        assert_eq!(where_it_lies(&link), Path::new("/not/there/game.zip"));
        let plain = dir.path().join("plain.zip");
        assert_eq!(where_it_lies(&plain), plain);
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::os::unix::fs::symlink(&b, &a).expect("link");
        std::os::unix::fs::symlink(&a, &b).expect("link");
        where_it_lies(&a);
    }
}
