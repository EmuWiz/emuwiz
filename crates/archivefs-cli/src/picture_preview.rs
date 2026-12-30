//! `rename-picture-preview`: where the artwork and manuals of a rename in
//! which games traded names lie, and where they belong. Read only: it opens
//! no database, takes no lock and writes, renames and fetches nothing.
use archivefs_core::dat::rom_organisation::picture_listing::{
    Action, Approved, DEFAULT_PICTURE_RULE, Evidence, Line, bytes_read, list_pictures_approving,
};
use archivefs_core::dat::rom_organisation::picture_repair;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub fn run(args: Vec<String>) -> Result<String, Box<dyn std::error::Error>> {
    let (mut journal, mut operation) = (None, None);
    let (mut ticked, mut every) = (BTreeSet::new(), false);
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--journal" => journal = args.next().map(PathBuf::from),
            "--operation" => operation = args.next(),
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
    let approved = if every {
        Approved::All
    } else {
        Approved::Folders(ticked)
    };
    let listing = list_pictures_approving(&journal, &operation, &approved);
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
        "Names claimed by more than one picture: {} identical (one is used), {} different (one is used, the others kept beside it). Names already holding a different picture: {}. Alternatives kept: {}.",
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
    let _ = writeln!(
        out,
        "Read {} MB of pictures and manuals.",
        bytes_read() / 1_000_000
    );
    out.push_str(&accounting(&listing.lines));
    out.push_str(&sections(&listing.lines, &listing.probable));
    for line in &listing.lines {
        let action = match line.action {
            Action::Move => "MOVE",
            Action::Copy => "COPY",
            Action::Reuse => "REUSE (identical file already there)",
            Action::Conflict => "CONFLICT (different file there: keep both)",
            Action::Retain => "KEEP (another game file still carries this name)",
            Action::Remove => "LEFT (no game file carries this name; the repair keeps it)",
            Action::Duplicate => {
                "DUPLICATE (identical picture placed; original to recovery storage)"
            }
            Action::AlternativeCopy => "COPY AS ALTERNATIVE (a different picture has the name)",
            Action::AlternativeMove => "MOVE AS ALTERNATIVE (a different picture has the name)",
            Action::GiveWay => "GIVE WAY (identical copies made; original to recovery storage)",
        };
        let evidence = match line.evidence {
            Evidence::Proven => "PROVEN",
            Evidence::Inferred => "INFERRED",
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
            Action::Reuse => "reuse identical",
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
            ("duplicate", "are identical copies, to recovery storage"),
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
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--journal" => journal = args.next().map(PathBuf::from),
            "--operation" => operation = args.next(),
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
            let approved = if every {
                Approved::All
            } else {
                Approved::Folders(ticked)
            };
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
    let _ = writeln!(
        out,
        "{} changes made, {} already done, {} failed, {} conflicts kept both.",
        report.made,
        report.already,
        report.failed.len(),
        report.conflicts.len()
    );
    for (file, why) in &report.failed {
        let _ = writeln!(out, "FAILED\t{}\t{why}", file.display());
    }
    Ok(out)
}

/// Proven, probable, ambiguous and unresolved: files and game associations.
fn sections(lines: &[Line], probable: &[Line]) -> String {
    let files = |some: &[&Line]| {
        some.iter()
            .map(|line| &line.from)
            .collect::<BTreeSet<_>>()
            .len()
    };
    let changes = |line: &&Line| {
        !matches!(
            line.action,
            Action::Retain | Action::Remove | Action::Conflict
        )
    };
    let proven: Vec<&Line> = lines
        .iter()
        .filter(|line| line.evidence == Evidence::Proven)
        .filter(changes)
        .collect();
    let guessed: Vec<&Line> = lines
        .iter()
        .filter(|line| line.evidence == Evidence::Inferred)
        .filter(changes)
        .filter(|line| line.action != Action::Reuse)
        .collect();
    let ambiguous: Vec<&Line> = lines
        .iter()
        .filter(|line| line.action == Action::Conflict && line.evidence == Evidence::Inferred)
        .collect();
    let unresolved: Vec<&Line> = lines
        .iter()
        .filter(|line| {
            matches!(line.action, Action::Retain | Action::Remove)
                || line.action == Action::Conflict && line.evidence == Evidence::Proven
        })
        .collect();
    let unticked: Vec<&Line> = probable.iter().collect();
    let mut out = String::new();
    for (name, some) in [
        ("PROVEN, selected", &proven),
        ("PROBABLE (file name only), ticked", &guessed),
        ("PROBABLE (file name only), not ticked", &unticked),
        ("AMBIGUOUS, left untouched", &ambiguous),
        ("UNRESOLVED, left as they are", &unresolved),
    ] {
        let _ = writeln!(
            out,
            "{name}: {} files, {} game associations",
            files(some),
            some.len()
        );
    }
    let mut folders: BTreeMap<&Path, Vec<&Line>> = BTreeMap::new();
    for line in &unticked {
        if let Some(folder) = line.to.as_deref().and_then(Path::parent) {
            folders.entry(folder).or_default().push(line);
        }
    }
    for (folder, some) in folders {
        let _ = writeln!(
            out,
            "Tick with --approve-probable {}: {} files, {} associations. For example:",
            folder.display(),
            files(&some),
            some.len()
        );
        for line in some.iter().take(3) {
            let to = line.to.as_deref().unwrap_or(folder);
            let _ = writeln!(out, "    {} -> {}", line.from.display(), to.display());
        }
    }
    out
}
