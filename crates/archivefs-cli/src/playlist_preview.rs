//! `playlist-repair-preview`: where the games of RetroArch playlists went.
//! Read only: it changes no playlist, opens the library read only, scans no
//! folder and writes only the evidence file named with `--lines`.
use archivefs_core::playlist_repair::apply as writer;
use archivefs_core::playlist_repair::{
    Counts, Disk, Kind, Left, PlaylistRead, Preview, Proof, Unread, library, preview, read_playlist,
};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |age| age.as_secs())
}

fn lists_in(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let meta = std::fs::symlink_metadata(&path);
        if meta.as_ref().is_ok_and(|meta| meta.file_type().is_dir()) {
            // RetroArch keeps favourites and history in `builtin`; the play
            // time logs and thumbnails in other folders are not playlists.
            if path.file_name().is_some_and(|name| name == "builtin") {
                lists_in(&path, found);
            }
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lpl"))
        {
            found.push(path);
        }
    }
}

fn counts_line(counts: &Counts) -> String {
    format!(
        "ticked {} (journal {}, checksum {}, catalogue {}); size match only, not ticked {}; name only {}; left: {} other system folder, {} several, {} checksum differs, {} same file twice, {} temporary, {} no match",
        counts.ticked(),
        counts.journal,
        counts.checksum,
        counts.catalogue,
        counts.size,
        counts.name_only,
        counts.other_system_folder,
        counts.several,
        counts.checksum_differs,
        counts.same_file_twice,
        counts.temporary,
        counts.no_match,
    )
}

fn words(kind: &Kind) -> (&'static str, String) {
    match kind {
        Kind::Proven(proof, to) => (
            match proof {
                archivefs_core::playlist_repair::Proof::Journal => "journal",
                archivefs_core::playlist_repair::Proof::Checksum => "checksum",
                archivefs_core::playlist_repair::Proof::Size => "size",
                archivefs_core::playlist_repair::Proof::Catalogue => "catalogue",
            },
            to.display().to_string(),
        ),
        Kind::NameOnly(to) => ("name-only", to.display().to_string()),
        Kind::Left(left) => match left {
            Left::TemporaryCopy => ("left-temporary", String::new()),
            Left::ChecksumDiffers(to) => ("left-checksum-differs", to.display().to_string()),
            Left::Several => ("left-several", String::new()),
            Left::OtherSystemFolder(to) => ("left-other-system-folder", to.display().to_string()),
            Left::SameFileAsAnotherEntry(to) => ("left-same-file-twice", to.display().to_string()),
            Left::NoMatch => ("left-no-match", String::new()),
        },
    }
}

struct Args {
    folders: Vec<PathBuf>,
    library: PathBuf,
    journal: PathBuf,
    lines_file: Option<PathBuf>,
    record: Option<PathBuf>,
    fingerprint: Option<String>,
    operation: Option<String>,
    logs: Option<PathBuf>,
    unticked: std::collections::BTreeSet<Proof>,
}

fn parse(name: &str, args: Vec<String>, needs_library: bool) -> Result<Args, String> {
    let usage = format!(
        "usage: {name} --lists <playlists folder> [--lists <folder>...] --library <library.sqlite3> --journal <rename journal folder> [--tier-off checksum|catalogue]... [--tier-on size] [--lines <file>] [--record <folder> --fingerprint <hex>] [--operation <id>] [--logs <playlists/logs folder>]"
    );
    let mut parsed = Args {
        folders: Vec::new(),
        library: PathBuf::new(),
        journal: PathBuf::new(),
        lines_file: None,
        record: None,
        fingerprint: None,
        operation: None,
        logs: None,
        unticked: std::collections::BTreeSet::from([Proof::Size]),
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--lists" => parsed.folders.extend(args.next().map(PathBuf::from)),
            "--library" => parsed.library = args.next().map(PathBuf::from).unwrap_or_default(),
            "--journal" => parsed.journal = args.next().map(PathBuf::from).unwrap_or_default(),
            "--lines" => parsed.lines_file = args.next().map(PathBuf::from),
            "--record" => parsed.record = args.next().map(PathBuf::from),
            "--fingerprint" => parsed.fingerprint = args.next(),
            "--operation" => parsed.operation = args.next(),
            "--logs" => parsed.logs = args.next().map(PathBuf::from),
            "--tier-on" => match args.next().as_deref() {
                Some("size") => {
                    parsed.unticked.remove(&Proof::Size);
                }
                _ => return Err(format!("--tier-on takes size.\n{usage}")),
            },
            "--tier-off" => {
                let tier = match args.next().as_deref() {
                    Some("checksum") => Proof::Checksum,
                    Some("size") => Proof::Size,
                    Some("catalogue") => Proof::Catalogue,
                    _ => {
                        return Err(format!(
                            "--tier-off takes checksum, size or catalogue.\n{usage}"
                        ));
                    }
                };
                parsed.unticked.insert(tier);
            }
            other => {
                return Err(format!(
                    "{name}: unknown argument {other}. Nothing was run.\n{usage}"
                ));
            }
        }
    }
    if needs_library
        && (parsed.library.as_os_str().is_empty() || parsed.journal.as_os_str().is_empty())
    {
        return Err(format!("{name} needs --library and --journal.\n{usage}"));
    }
    if needs_library && parsed.folders.is_empty() {
        return Err(format!(
            "{name} needs at least one --lists folder.\n{usage}"
        ));
    }
    Ok(parsed)
}

type Prepared = (Vec<PlaylistRead>, Vec<Unread>, Preview);

/// What a preview and an apply both start from: the lists read, and the preview.
fn prepare(args: &Args) -> Result<Prepared, Box<dyn std::error::Error>> {
    let mut files = Vec::new();
    for folder in &args.folders {
        lists_in(folder, &mut files);
    }
    let (mut lists, mut unread): (Vec<PlaylistRead>, Vec<Unread>) = (Vec::new(), Vec::new());
    for file in &files {
        match read_playlist(file) {
            Ok(list) => lists.push(list),
            Err(why) => unread.push(why),
        }
    }
    let evidence = library::evidence(&args.library, &args.journal)?;
    let exists = |path: &Path| std::fs::metadata(path).is_ok();
    let size_of = |path: &Path| std::fs::metadata(path).ok().map(|meta| meta.len());
    let result = preview(
        &lists,
        &evidence,
        &Disk {
            exists: &exists,
            size_of: &size_of,
        },
    );
    Ok((lists, unread, result))
}

/// `playlist-repair-apply`: writes exactly what the preview with this
/// fingerprint showed.
pub fn apply(args: Vec<String>) -> Result<String, Box<dyn std::error::Error>> {
    let args = parse("playlist-repair-apply", args, true)?;
    let (Some(record), Some(fingerprint)) = (args.record.clone(), args.fingerprint.clone()) else {
        return Err("playlist-repair-apply needs --record <folder> and --fingerprint <what the preview printed>. Nothing was changed.".into());
    };
    let (lists, _, result) = prepare(&args)?;
    let plans = writer::plans(&result, &lists, &args.unticked);
    let now = writer::fingerprint(&plans);
    if now != fingerprint {
        return Err(format!(
            "The preview is not what it was (its fingerprint is {now}, not {fingerprint}): a list, a file or the records changed. Preview again. Nothing was changed."
        )
        .into());
    }
    let stamp = now_unix();
    let operation = args.operation.unwrap_or_else(|| format!("pr-{stamp}"));
    std::fs::create_dir_all(&record)?;
    let running = archivefs_core::retroarch_playlist_relink::retroarch_is_running();
    let done = writer::apply_watching(
        &record,
        &operation,
        &plans,
        running,
        &archivefs_core::retroarch_playlist_relink::retroarch_is_running,
        stamp,
        // Only the lists that keep their play-time logs in the folder named.
        &|list| {
            archivefs_core::playlist_repair::logs::beside(list)
                .filter(|logs| args.logs.as_ref() == Some(logs))
        },
    )?;
    let mut out = format!(
        "Playlist repair {}: {} lists rewritten, {} entries re-pointed; a copy of each list is kept beside it.\n",
        done.operation,
        done.written.len(),
        done.entries
    );
    if let Some(why) = &done.stopped {
        let _ = writeln!(out, "Stopped before it was done: {why}");
    }
    for (list, why) in &done.skipped {
        let _ = writeln!(out, "Left as it is: {}: {why}", list.display());
    }
    let _ = writeln!(
        out,
        "Play-time logs renamed with their games: {}",
        done.logs_moved
    );
    for (log, why) in &done.logs_left {
        let _ = writeln!(out, "Log left where it is: {}: {why}", log.display());
    }
    let _ = writeln!(
        out,
        "Undo: playlist-repair-undo --record {} --operation {}",
        record.display(),
        done.operation
    );
    Ok(out)
}

/// `playlist-repair-undo`: takes a repair back.
pub fn undo(args: Vec<String>) -> Result<String, Box<dyn std::error::Error>> {
    let args = parse("playlist-repair-undo", args, false)?;
    let (Some(record), Some(operation)) = (args.record, args.operation) else {
        return Err("playlist-repair-undo needs --record <folder> and --operation <id>. Nothing was changed.".into());
    };
    let running = archivefs_core::retroarch_playlist_relink::retroarch_is_running();
    let done = writer::undo(&record, &operation, running, now_unix())?;
    let mut out = format!(
        "Playlist repair {operation} taken back: {} lists put back byte for byte, {} by path (they had been written to since), {} play-time logs back under their names.\n",
        done.restored.len(),
        done.by_path.len(),
        done.logs_back
    );
    for (list, why) in &done.left {
        let _ = writeln!(out, "Left as it is: {}: {why}", list.display());
    }
    Ok(out)
}

pub fn run(args: Vec<String>) -> Result<String, Box<dyn std::error::Error>> {
    let args = parse("playlist-repair-preview", args, true)?;
    let started = std::time::Instant::now();
    let (lists, unread, result) = prepare(&args)?;
    let mut out = String::new();
    let entries: usize = lists.iter().map(|list| list.entries.len()).sum();
    let _ = writeln!(
        out,
        "Playlist repair preview (read only; nothing was changed): {} lists read, {} not read, {entries} entries, {} with their file there, {} without.",
        lists.len(),
        unread.len(),
        result.fine,
        result.lines.len()
    );
    for (list, counts) in result.by_list() {
        let _ = writeln!(
            out,
            "  {}: {} without their file: {}",
            list.display(),
            counts.all(),
            counts_line(&counts)
        );
    }
    let _ = writeln!(out, "All lists: {}", counts_line(&result.total()));
    for (old, now) in &result.folders {
        let _ = writeln!(
            out,
            "Folder mapping derived: {} -> {}",
            old.display(),
            now.display()
        );
    }
    for one in &unread {
        let _ = writeln!(out, "Not read: {}: {}", one.playlist.display(), one.why);
    }
    let plans = writer::plans(&result, &lists, &args.unticked);
    let _ = writeln!(
        out,
        "Fingerprint of what an apply would write ({} lists): {}",
        plans.len(),
        writer::fingerprint(&plans)
    );
    if let Some(file) = args.lines_file {
        let mut text = String::new();
        for line in &result.lines {
            let (kind, to) = words(&line.kind);
            let member = line
                .member
                .as_deref()
                .map(|m| format!("#{m}"))
                .unwrap_or_default();
            let _ = writeln!(
                text,
                "{}\t{}{member}\t{kind}\t{to}",
                line.playlist.display(),
                line.old.display()
            );
        }
        std::fs::write(&file, text)?;
        let _ = writeln!(out, "Every line is in {}", file.display());
    }
    let _ = writeln!(out, "Took {:.1} s.", started.elapsed().as_secs_f64());
    Ok(out)
}
