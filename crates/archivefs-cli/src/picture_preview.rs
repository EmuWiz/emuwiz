//! `rename-picture-preview`: where the artwork and manuals of a rename in
//! which games traded names lie, and where they belong. Read only: it opens
//! no database, takes no lock and writes, renames and fetches nothing.
use archivefs_core::dat::rom_organisation::picture_listing::{
    Action, Approved, DEFAULT_PICTURE_RULE, Evidence, Line, PictureListing, bytes_read,
    list_pictures_by_size,
};
use archivefs_core::dat::rom_organisation::picture_repair;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn approval(every: bool, ticked: BTreeSet<PathBuf>, shared: BTreeSet<PathBuf>) -> Approved {
    let probable = if every {
        Approved::All
    } else {
        Approved::Folders(ticked)
    };
    if shared.is_empty() {
        probable
    } else {
        Approved::Taking {
            probable: Box::new(probable),
            shared,
        }
    }
}

pub fn run(args: Vec<String>) -> Result<String, Box<dyn std::error::Error>> {
    let (mut journal, mut operation) = (None, None);
    let (mut ticked, mut every) = (BTreeSet::new(), false);
    let mut shared = BTreeSet::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--journal" => journal = args.next().map(PathBuf::from),
            "--operation" => operation = args.next(),
            "--take-shared-name" => shared.extend(args.next().map(PathBuf::from)),
            "--approve-probable" => ticked.extend(args.next().map(PathBuf::from)),
            "--approve-all-probable" => every = true,
            other => {
                return Err(format!(
                    "rename-picture-preview: unknown argument {other}. Nothing was run.\n\
                     usage: rename-picture-preview --journal <rename-transactions folder> --operation <id>"
                )
                .into());
            }
        }
    }
    let (Some(journal), Some(operation)) = (journal, operation) else {
        return Err("rename-picture-preview needs --journal <folder> and --operation <id>".into());
    };
    let approved = approval(every, ticked, shared);
    let started = std::time::Instant::now();
    let listing = list_pictures_by_size(&journal, &operation, &approved);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Pictures and manuals of operation {operation} (read only; nothing was changed):"
    );
    let _ = writeln!(
        out,
        "{} in place, {} to move, {} blocked by a file nothing frees, {} without a picture found, {} shared by more than one game file.",
        listing.in_place,
        listing.moves.len(),
        listing.blocked.len(),
        listing.without_picture,
        listing.shared.len()
    );
    let giving_way = listing
        .lines
        .iter()
        .filter(|line| line.action == Action::GiveWay)
        .count();
    let _ = writeln!(
        out,
        "{giving_way} shared originals give way to a renamed game's own picture."
    );
    let _ = writeln!(
        out,
        "Names claimed by more than one picture: {} of the same size (one is used), {} different (one is used, the others kept beside it). Names already holding a different picture: {}. Alternatives kept: {}.",
        listing.contested_identical,
        listing.contested_different,
        listing.occupied,
        listing.alternatives.len()
    );
    let _ = writeln!(out, "Rule: {}", DEFAULT_PICTURE_RULE);
    let _ = writeln!(
        out,
        "Preview fingerprint: {}",
        picture_repair::fingerprint_of(&journal, &operation, &listing)?
    );
    out.push_str(&accounting(&listing.lines));
    out.push_str(&groups(&listing));
    let _ = writeln!(
        out,
        "Preview took {} seconds; {} MB of content read. Files of the same size are checked by checksum before anything moves.",
        started.elapsed().as_secs(),
        bytes_read() / 1_000_000
    );
    for line in &listing.lines {
        let action = match line.action {
            Action::Move => "MOVE",
            Action::Copy => "COPY",
            Action::Reuse => "REUSE (same size there: checked by checksum before anything moves)",
            Action::Conflict => "CONFLICT (different file there: keep both)",
            Action::Retain => "KEEP (another game file still carries this name)",
            Action::Remove => "LEFT (no game file carries this name; the repair keeps it)",
            Action::Duplicate => {
                "DUPLICATE (same size placed: checked by checksum, then original to recovery storage)"
            }
            Action::AlternativeCopy => "COPY AS ALTERNATIVE (a different picture has the name)",
            Action::AlternativeMove => "MOVE AS ALTERNATIVE (a different picture has the name)",
            Action::GiveWay => {
                "GIVE WAY (copies checked by checksum, then original to recovery storage)"
            }
        };
        let evidence = match line.evidence {
            Evidence::Proven => "PROVEN",
            Evidence::Inferred => "INFERRED",
        };
        let action = if listing.name_shared.contains(&line.from) {
            format!("NAME SHARED WITH A GAME NOT RENAMED: {action}")
        } else {
            action.to_string()
        };
        let _ = match &line.to {
            Some(to) => writeln!(
                out,
                "{evidence}\t{action}\t{}\t->\t{}",
                line.from.display(),
                to.display()
            ),
            None => writeln!(out, "{evidence}\t{action}\t{}", line.from.display()),
        };
    }
    Ok(out)
}

/// Files, not rows: one picture shared by several games has several rows.
fn accounting(lines: &[Line]) -> String {
    let mut actions: BTreeMap<&str, (usize, BTreeSet<&Path>)> = BTreeMap::new();
    let mut parked: BTreeMap<&Path, BTreeSet<&str>> = BTreeMap::new();
    let mut retired = BTreeSet::new();
    for line in lines {
        let action = match line.action {
            Action::Move => "move",
            Action::Copy => "copy",
            Action::AlternativeMove => "move as alternative",
            Action::AlternativeCopy => "copy as alternative",
            Action::Reuse => "same size already there",
            Action::Retain => "keep",
            Action::Remove => "left",
            Action::Duplicate => "duplicate",
            Action::GiveWay => "give way",
            Action::Conflict => "conflict",
        };
        let found = actions.entry(action).or_default();
        found.0 += 1;
        found.1.insert(&line.from);
        if matches!(line.action, Action::Duplicate | Action::GiveWay) {
            retired.insert(line.from.as_path());
        }
        if line.from.to_string_lossy().contains(" (swapping") {
            parked.entry(&line.from).or_default().insert(action);
        }
    }
    let mut out = String::new();
    for (action, (rows, files)) in actions {
        let _ = writeln!(out, "  {action}: {} files, {rows} rows", files.len());
    }
    let _ = writeln!(
        out,
        "{} redundant originals go to recovery storage (.emuwiz-quarantine); none is deleted.",
        retired.len()
    );
    let mut ends: BTreeMap<&str, usize> = BTreeMap::new();
    for found in parked.values() {
        let end = [
            ("move", "take a game's name"),
            ("move as alternative", "are kept as alternatives"),
            ("duplicate", "are same-size copies, to recovery storage"),
            (
                "give way",
                "are copied to each game, then to recovery storage",
            ),
            ("conflict", "are in conflict"),
        ]
        .into_iter()
        .find(|(action, _)| found.contains(action))
        .map_or("stay under the temporary name", |(_, words)| words);
        *ends.entry(end).or_default() += 1;
    }
    let _ = writeln!(out, "Files under temporary names: {}", parked.len());
    for (end, count) in ends {
        let _ = writeln!(out, "  {count} {end}");
    }
    out
}

/// `rename-picture-repair`: does what one preview showed, or takes it back.
pub fn repair(args: Vec<String>) -> Result<String, Box<dyn std::error::Error>> {
    const USAGE: &str = "usage: rename-picture-repair --journal <folder> --operation <id> \
                         (--preview <fingerprint> | --undo)";
    let (mut journal, mut operation, mut preview, mut undo) = (None, None, None, false);
    let (mut ticked, mut every) = (BTreeSet::new(), false);
    let mut shared = BTreeSet::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--journal" => journal = args.next().map(PathBuf::from),
            "--operation" => operation = args.next(),
            "--take-shared-name" => shared.extend(args.next().map(PathBuf::from)),
            "--preview" => preview = args.next(),
            "--undo" => undo = true,
            "--approve-probable" => ticked.extend(args.next().map(PathBuf::from)),
            "--approve-all-probable" => every = true,
            other => {
                return Err(format!("unknown argument {other}. Nothing was run.\n{USAGE}").into());
            }
        }
    }
    let (Some(journal), Some(operation)) = (journal, operation) else {
        return Err(format!("Nothing was run.\n{USAGE}").into());
    };
    let report = match (preview, undo) {
        (Some(preview), false) => {
            let approved = approval(every, ticked, shared);
            picture_repair::apply(&journal, &operation, &preview, &approved)?
        }
        (None, true) => picture_repair::take_back(&journal, &operation)?,
        _ => return Err(format!("Nothing was run.\n{USAGE}").into()),
    };
    let left = picture_repair::rounds(&journal, &operation)?.len();
    let mut out = if report.made == 0 && report.already == 0 && report.failed.is_empty() {
        "Nothing new to do; nothing was changed.\n".to_string()
    } else {
        String::new()
    };
    let _ = writeln!(
        out,
        "Undo takes back the latest repair only; {left} repair(s) are recorded."
    );
    if report.differed > 0 {
        let _ = writeln!(
            out,
            "{} files had the same size as the one at their name but different content, unlike the preview; both were kept.",
            report.differed
        );
    }
    let _ = writeln!(
        out,
        "{} changes made, {} already done, {} failed, {} conflicts kept both.",
        report.made,
        report.already,
        report.failed.len(),
        report.conflicts.len()
    );
    if report.same_size_there + report.needed_nothing > 0 {
        let _ = writeln!(
            out,
            "{} pictures at ordinary names were not touched: a same-size picture is already at the wanted name. {} more needed nothing. They are no longer shown as waiting; the earlier History entries are kept beside the new ones and Undo restores them.",
            report.same_size_there, report.needed_nothing
        );
    }
    if !report.left.is_empty() {
        let _ = writeln!(
            out,
            "{} more could not be made because a file was not what the preview took it for. Each was left exactly as it is and is no part of this repair or its Undo; preview again to see what can still be done.",
            report.left.len()
        );
    }
    for (file, why) in &report.left {
        let _ = writeln!(out, "LEFT\t{}\t{why}", file.display());
    }
    for (file, why) in &report.failed {
        let _ = writeln!(out, "FAILED\t{}\t{why}", file.display());
    }
    Ok(out)
}

const GROUPS: [&str; 6] = [
    "name shared with another game file that was not renamed",
    "proven, selected",
    "probable (file name only), ticked",
    "probable (file name only), not ticked",
    "ambiguous, left untouched",
    "unresolved, left as they are",
];

/// What happens to a file, the most telling first: a file with several rows is
/// counted under the first of these it has.
const ENDS: [(Action, &str); 10] = [
    (Action::AlternativeMove, "move as alternative"),
    (Action::Move, "move"),
    (Action::Duplicate, "duplicate to recovery"),
    (Action::GiveWay, "copy, then recovery"),
    (Action::AlternativeCopy, "copy as alternative"),
    (Action::Copy, "copy"),
    (Action::Conflict, "conflict"),
    (Action::Reuse, "already there"),
    (Action::Retain, "keep"),
    (Action::Remove, "keep"),
];

/// Every file once: its group, and what happens to it.
fn groups(listing: &PictureListing) -> String {
    let mut rows: BTreeMap<&Path, Vec<&Line>> = BTreeMap::new();
    for line in &listing.lines {
        rows.entry(&line.from).or_default().push(line);
    }
    let unticked: BTreeSet<&Path> = listing
        .probable
        .iter()
        .map(|line| line.from.as_path())
        .collect();
    for line in &listing.probable {
        rows.entry(&line.from).or_default();
    }
    let changes = |line: &&&Line| {
        !matches!(
            line.action,
            Action::Retain | Action::Remove | Action::Conflict
        )
    };
    let mut table: BTreeMap<(usize, &str), (usize, usize)> = BTreeMap::new();
    for (from, lines) in &rows {
        let group = if listing.name_shared.contains(*from) {
            0
        } else if lines
            .iter()
            .filter(changes)
            .any(|line| line.evidence == Evidence::Proven)
        {
            1
        } else if lines
            .iter()
            .filter(changes)
            .any(|line| line.action != Action::Reuse)
        {
            2
        } else if unticked.contains(from) {
            3
        } else if lines
            .iter()
            .any(|line| line.action == Action::Conflict && line.evidence == Evidence::Inferred)
        {
            4
        } else {
            5
        };
        let end = ENDS
            .iter()
            .find(|(action, _)| lines.iter().any(|line| line.action == *action))
            .map_or("not ticked", |(_, words)| words);
        let found = table.entry((group, end)).or_default();
        found.0 += 1;
        found.1 += lines.len().max(1);
    }
    let mut out = format!("Each file once ({} files):\n", rows.len());
    for (number, name) in GROUPS.iter().enumerate() {
        let here: Vec<_> = table.iter().filter(|((g, _), _)| *g == number).collect();
        let files: usize = here.iter().map(|(_, (files, _))| files).sum();
        let _ = writeln!(out, "{name}: {files} files");
        for ((_, end), (files, associations)) in here {
            let _ = writeln!(
                out,
                "    {end}: {files} files, {associations} game associations"
            );
        }
    }
    let mut folders: BTreeMap<&Path, Vec<&Line>> = BTreeMap::new();
    for line in &listing.probable {
        if let Some(folder) = line.to.as_deref().and_then(Path::parent) {
            folders.entry(folder).or_default().push(line);
        }
    }
    for (folder, some) in folders {
        let _ = writeln!(
            out,
            "Tick with --approve-probable {}: {} associations. For example:",
            folder.display(),
            some.len()
        );
        for line in some.iter().take(3) {
            let to = line.to.as_deref().unwrap_or(folder);
            let _ = writeln!(out, "    {} -> {}", line.from.display(), to.display());
        }
    }
    let shared: BTreeSet<&Path> = listing
        .lines
        .iter()
        .filter(|line| listing.name_shared.contains(&line.from))
        .filter_map(|line| line.to.as_deref().and_then(Path::parent))
        .collect();
    for folder in shared {
        let _ = writeln!(
            out,
            "To give the renamed game's picture a shared name instead: --take-shared-name {}",
            folder.display()
        );
    }
    let proven_left = rows.iter().filter(|(from, lines)| {
        !listing.name_shared.contains(**from)
            && lines
                .iter()
                .any(|line| line.action == Action::Conflict && line.evidence == Evidence::Proven)
    });
    for (from, lines) in proven_left {
        let held = lines
            .iter()
            .find(|line| line.action == Action::Conflict)
            .and_then(|line| line.to.as_deref());
        let _ = writeln!(
            out,
            "Unresolved: {} stays, because {} holds a picture the records cannot say the owner of.",
            from.display(),
            held.map_or_else(|| "its name".to_string(), |to| to.display().to_string())
        );
    }
    out
}
