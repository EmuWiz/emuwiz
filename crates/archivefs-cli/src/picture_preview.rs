//! `rename-picture-preview`: where the artwork and manuals of a rename in
//! which games traded names lie, and where they belong. Read only: it opens
//! no database, takes no lock and writes, renames and fetches nothing.
use archivefs_core::dat::rom_organisation::picture_listing::{
    Action, DEFAULT_PICTURE_RULE, Evidence, list_pictures,
};
use std::fmt::Write as _;
use std::path::PathBuf;

pub fn run(args: Vec<String>) -> Result<String, Box<dyn std::error::Error>> {
    let (mut journal, mut operation) = (None, None);
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--journal" => journal = args.next().map(PathBuf::from),
            "--operation" => operation = args.next(),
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
    let listing = list_pictures(&journal, &operation);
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
    for line in &listing.lines {
        let action = match line.action {
            Action::Move => "MOVE",
            Action::Copy => "COPY",
            Action::Reuse => "REUSE (identical file already there)",
            Action::Conflict => "CONFLICT (different file there: keep both)",
            Action::Retain => "KEEP (another game file still carries this name)",
            Action::Remove => "REMOVE ORIGINAL (no game file carries this name)",
            Action::Duplicate => "DUPLICATE (identical picture placed at that name)",
            Action::AlternativeCopy => "COPY AS ALTERNATIVE (a different picture has the name)",
            Action::AlternativeMove => "MOVE AS ALTERNATIVE (a different picture has the name)",
            Action::GiveWay => "GIVE WAY (identical copies made; the name goes to another game)",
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
