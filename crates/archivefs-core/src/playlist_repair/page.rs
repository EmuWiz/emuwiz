//! What the playlist-repair page says, in plain words, from a preview. Kept
//! here, apart from the window, so the words and the counts can be tested.

use super::{Counts, Kind, PlaylistRead, Preview, Proof, Unread};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// One tick of the page: a whole tier of proof, its words and its count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierLine {
    pub proof: Proof,
    pub label: &'static str,
    /// Entries of the list this tier would re-point: the figure a repair
    /// reports, so the button and the result agree.
    pub count: usize,
    /// The distinct files behind those entries: fewer when a list names one
    /// file twice (for example once with an archive member, once without).
    pub files: usize,
    /// Whether the tier is ticked before the person touches anything.
    pub ticked_by_default: bool,
}

/// One playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListLine {
    pub playlist: PathBuf,
    /// The name RetroArch shows: the file name without `.lpl`.
    pub name: String,
    pub tiers: Vec<TierLine>,
    /// Shown but never ticked: the name alone is not proof.
    pub name_only: usize,
    /// Entries left exactly as they are, with the reasons in words.
    pub left: Vec<String>,
    /// Entries whose file is there and need nothing.
    pub fine: usize,
}

/// A playlist EmuWiz does not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotRead {
    pub playlist: PathBuf,
    pub name: String,
    /// What is wrong with it.
    pub why: String,
    /// What the person can do.
    pub what_to_do: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Page {
    pub lists: Vec<ListLine>,
    pub not_read: Vec<NotRead>,
}

fn name_of(path: &std::path::Path) -> String {
    path.file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn left_lines(counts: &Counts) -> Vec<String> {
    [
        (
            counts.other_system_folder,
            "the only file of that name is in another system's folder",
        ),
        (counts.several, "several files fit, and none is chosen"),
        (
            counts.checksum_differs,
            "a file of that name is there, but its checksum differs from the list's",
        ),
        (
            counts.same_file_twice,
            "two entries would name the same file",
        ),
        (counts.temporary, "a temporary copy made for one launch"),
        (counts.no_match, "no file of that name was found"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, why)| format!("{count} left as they are: {why}"))
    .collect()
}

/// The page for a preview; `unread` are the lists that could not be read.
#[must_use]
pub fn page(preview: &Preview, lists: &[PlaylistRead], unread: &[Unread]) -> Page {
    let counts = preview.by_list();
    let mut out = Page::default();
    for list in lists {
        let fine = list
            .entries
            .len()
            .saturating_sub(counts.get(&list.path).map_or(0, Counts::all));
        let Some(counts) = counts.get(&list.path) else {
            continue;
        };
        // How often the list names each file, so a file listed twice counts
        // as the two entries a repair will really change.
        let mut named: std::collections::BTreeMap<&std::path::Path, usize> =
            std::collections::BTreeMap::new();
        for entry in &list.entries {
            *named.entry(entry.file.as_path()).or_insert(0) += 1;
        }
        let tier = |proof: Proof, files: usize| TierLine {
            proof,
            label: proof.label(),
            count: preview
                .lines
                .iter()
                .filter(|line| {
                    line.playlist == list.path
                        && matches!(&line.kind, Kind::Proven(kind, _) if *kind == proof)
                })
                .map(|line| named.get(line.old.as_path()).copied().unwrap_or(1).max(1))
                .sum(),
            files,
            ticked_by_default: proof.ticked_by_default(),
        };
        out.lists.push(ListLine {
            playlist: list.path.clone(),
            name: name_of(&list.path),
            tiers: vec![
                tier(Proof::Journal, counts.journal),
                tier(Proof::Checksum, counts.checksum),
                tier(Proof::Catalogue, counts.catalogue),
                tier(Proof::Size, counts.size),
            ]
            .into_iter()
            .filter(|line| line.count > 0)
            .collect(),
            name_only: counts.name_only,
            left: left_lines(counts),
            fine,
        });
    }
    out.lists.sort_by(|a, b| a.name.cmp(&b.name));
    for list in unread {
        out.not_read.push(NotRead {
            playlist: list.playlist.clone(),
            name: name_of(&list.playlist),
            why: list.why.clone(),
            what_to_do: WHAT_TO_DO,
        });
    }
    out.not_read.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// What a person can do about a list EmuWiz cannot read.
pub const WHAT_TO_DO: &str = "EmuWiz leaves it exactly as it is, so nothing in it can be damaged. To fix its paths, remove the old entries in RetroArch and scan the games again.";

/// The tiers a person has not ticked when the page opens.
#[must_use]
pub fn default_unticked() -> BTreeSet<Proof> {
    BTreeSet::from([Proof::Size])
}

/// The heading of the page's not-read part.
pub const NOT_READ_HEADING: &str = "Not read: not a playlist EmuWiz understands";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playlist_repair::{Disk, Entry, Evidence, RecordedFile, preview};
    use std::path::Path;

    fn entry(path: &str) -> Entry {
        Entry {
            file: PathBuf::from(path),
            member: None,
            crc: None,
        }
    }

    #[test]
    fn the_page_labels_each_tier_apart_and_a_size_match_is_not_ticked_or_called_verified() {
        let mut evidence = Evidence::default();
        evidence.files.insert(
            "/old/gb/a.gb".into(),
            RecordedFile {
                size: Some(10),
                ..RecordedFile::default()
            },
        );
        let lists = [PlaylistRead {
            path: "/p/Nintendo - Game Boy.lpl".into(),
            sha256: String::new(),
            entries: vec![entry("/old/gb/a.gb"), entry("/old/gb/gone.gb")],
        }];
        let there = [("/new/gb/a.gb".to_string(), 10u64)];
        let exists = |path: &Path| there.iter().any(|(name, _)| Path::new(name) == path);
        let size_of = |path: &Path| {
            there
                .iter()
                .find(|(name, _)| Path::new(name) == path)
                .map(|(_, size)| *size)
        };
        let got = preview(
            &lists,
            &evidence,
            &Disk {
                exists: &exists,
                size_of: &size_of,
            },
        );
        let shown = page(&got, &lists, &[]);
        assert_eq!(shown.lists.len(), 1);
        let line = &shown.lists[0];
        assert_eq!(line.name, "Nintendo - Game Boy");
        let size = line.tiers.iter().find(|t| t.proof == Proof::Size);
        if let Some(size) = size {
            assert!(!size.ticked_by_default);
            assert!(size.label.contains("not verified"));
            assert!(!size.label.contains("same file"));
        }
        assert!(
            line.left
                .iter()
                .any(|text| text.contains("no file of that name"))
        );
        assert!(default_unticked().contains(&Proof::Size));
    }

    #[test]
    fn a_list_that_cannot_be_read_is_named_with_what_is_wrong_and_what_to_do() {
        let unread = [Unread {
            playlist: "/p/Broken.lpl".into(),
            why: crate::retroarch_playlist_relink::NOT_UTF8_REASON.into(),
        }];
        let shown = page(&Preview::default(), &[], &unread);
        assert_eq!(shown.not_read.len(), 1);
        assert_eq!(shown.not_read[0].name, "Broken");
        assert!(shown.not_read[0].why.contains("not readable text"));
        assert!(shown.not_read[0].what_to_do.contains("RetroArch"));
        assert!(NOT_READ_HEADING.starts_with("Not read"));
    }
}
