//! `playlist-repair-preview`: where the games of RetroArch playlists went.
//! Read only: it changes no playlist, opens the library read only, scans no
//! folder and writes only the evidence file named with `--lines`.
use archivefs_core::playlist_repair::{
    Counts, Disk, Kind, Left, PlaylistRead, library, preview, read_playlist,
};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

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
        "ticked {} (journal {}, checksum {}, size {}, catalogue {}); name only {}; left: {} other system folder, {} several, {} checksum differs, {} same file twice, {} temporary, {} no match",
        counts.ticked(),
        counts.journal,
        counts.checksum,
        counts.size,
        counts.catalogue,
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

pub fn run(args: Vec<String>) -> Result<String, Box<dyn std::error::Error>> {
    let usage = "usage: playlist-repair-preview --lists <playlists folder> [--lists <folder>...] --library <library.sqlite3> --journal <rename journal folder> [--lines <file to write>]";
    let (mut folders, mut library_path, mut journal, mut lines_file) =
        (Vec::new(), None, None, None);
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--lists" => folders.extend(args.next().map(PathBuf::from)),
            "--library" => library_path = args.next().map(PathBuf::from),
            "--journal" => journal = args.next().map(PathBuf::from),
            "--lines" => lines_file = args.next().map(PathBuf::from),
            other => {
                return Err(format!(
                    "playlist-repair-preview: unknown argument {other}. Nothing was run.\n{usage}"
                )
                .into());
            }
        }
    }
    let (Some(library_path), Some(journal)) = (library_path, journal) else {
        return Err(
            format!("playlist-repair-preview needs --library and --journal.\n{usage}").into(),
        );
    };
    if folders.is_empty() {
        return Err(
            format!("playlist-repair-preview needs at least one --lists folder.\n{usage}").into(),
        );
    }
    let started = std::time::Instant::now();
    let mut files = Vec::new();
    for folder in &folders {
        lists_in(folder, &mut files);
    }
    let (mut lists, mut unread): (Vec<PlaylistRead>, Vec<_>) = (Vec::new(), Vec::new());
    for file in &files {
        match read_playlist(file) {
            Ok(list) => lists.push(list),
            Err(why) => unread.push(why),
        }
    }
    let evidence = library::evidence(&library_path, &journal)?;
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
    if let Some(file) = lines_file {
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
