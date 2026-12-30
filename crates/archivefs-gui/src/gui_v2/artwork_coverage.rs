//! The Game Library's view of artwork coverage: which games lack which
//! pictures, counted and selected from the shared coverage store. Reading the
//! store touches the disk, so [`read_snapshot`] belongs on a worker; the page
//! only holds the finished [`Snapshot`].

use std::collections::HashSet;
use std::sync::Arc;

use archivefs_core::metadata_engine::coverage::{
    ArtKind, CoverageCounts, CoverageFilter, CoverageStore, KindCounts,
};

/// Which games the artwork filter keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ArtworkView {
    #[default]
    Any,
    MissingCover,
    MissingScreenshot,
    MissingLogo,
    MissingBanner,
    /// Lacking a genuine picture of at least one kind.
    Incomplete,
    /// No genuine picture of any kind.
    NoArtwork,
}

impl ArtworkView {
    pub const ALL: [Self; 7] = [
        Self::Any,
        Self::MissingCover,
        Self::MissingScreenshot,
        Self::MissingLogo,
        Self::MissingBanner,
        Self::Incomplete,
        Self::NoArtwork,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "Any artwork",
            Self::MissingCover => "Missing cover",
            Self::MissingScreenshot => "Missing screenshot",
            Self::MissingLogo => "Missing logo",
            Self::MissingBanner => "Missing banner",
            Self::Incomplete => "Incomplete artwork",
            Self::NoArtwork => "No artwork at all",
        }
    }

    /// The query the shared store answers for this view; `None` for no
    /// artwork filter.
    pub fn query(self, system: Option<&str>) -> Option<CoverageFilter> {
        let missing = match self {
            Self::Any => return None,
            Self::MissingCover => vec![ArtKind::Cover],
            Self::MissingScreenshot => vec![ArtKind::Screenshot],
            Self::MissingLogo => vec![ArtKind::Logo],
            Self::MissingBanner => vec![ArtKind::Banner],
            Self::Incomplete => ArtKind::ALL.to_vec(),
            Self::NoArtwork => Vec::new(),
        };
        Some(CoverageFilter {
            system: system.map(str::to_string),
            missing,
            no_artwork: self == Self::NoArtwork,
        })
    }
}

/// What a worker read from the store: counts and, for an artwork view, every
/// matching game id (not one page), so "select all matching" spans pages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub generation: u64,
    pub counts: CoverageCounts,
    /// `None` when no artwork filter is on.
    pub matching: Option<Arc<HashSet<i64>>>,
}

const PAGE: u32 = 5_000;

/// Reads counts for `system` and, when `view` filters, the matching ids.
pub(super) fn read_snapshot(
    store: &CoverageStore,
    system: Option<&str>,
    view: ArtworkView,
) -> Result<Snapshot, String> {
    let generation = store.generation()?;
    let counts = store.counts(system)?;
    let matching = match view.query(system) {
        None => None,
        Some(query) => {
            let mut ids = HashSet::new();
            let mut after = None;
            loop {
                let page = store.matching_ids(&query, after, PAGE)?;
                let Some(last) = page.last().copied() else {
                    break;
                };
                let full = page.len() as u32 == PAGE;
                ids.extend(page);
                if !full {
                    break;
                }
                after = Some(last);
            }
            Some(Arc::new(ids))
        }
    };
    Ok(Snapshot {
        generation,
        counts,
        matching,
    })
}

/// Whole-number percentage of `part` in `total`; 0 when nothing is counted.
pub(super) fn percent(part: u64, total: u64) -> u64 {
    if total == 0 {
        0
    } else {
        (part * 100 + total / 2) / total
    }
}

/// "Covers: 812 of 1,000 (81%) · 40 still to download · 12 console pictures
/// only · 136 none" for one kind.
pub(super) fn kind_line(kind: ArtKind, counts: &KindCounts, total: u64) -> String {
    let name = match kind {
        ArtKind::Cover => "Covers",
        ArtKind::Screenshot => "Screenshots",
        ArtKind::Logo => "Logos",
        ArtKind::Banner => "Banners",
    };
    let have = counts.local;
    format!(
        "{name}: {have} of {total} on this computer ({}%) · {} still to download · {} console picture only · {} none",
        percent(have, total),
        counts.to_download,
        counts.placeholder,
        counts.absent,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::metadata_engine::coverage::{ArtState, GameArt};

    fn game(id: i64, system: &str, states: [ArtState; 4]) -> GameArt {
        GameArt {
            archive_id: id,
            system: system.to_string(),
            states,
        }
    }

    #[test]
    fn views_select_across_pages_and_by_system_without_naming_a_title() {
        use ArtState::{Absent, Local, Placeholder, ToDownload};
        let root = tempfile::tempdir().unwrap();
        let mut store = CoverageStore::open(root.path()).unwrap();
        let mut games = vec![
            game(1, "Mega Drive", [Local; 4]),
            game(2, "Mega Drive", [Placeholder, Local, Local, Local]),
            game(3, "SNES", [ToDownload, Absent, Absent, Absent]),
        ];
        // More than one page of games with no artwork at all.
        for id in 10..10 + i64::from(PAGE) + 7 {
            games.push(game(id, "SNES", [Absent; 4]));
        }
        store.record(&games).unwrap();

        let none = read_snapshot(&store, None, ArtworkView::NoArtwork).unwrap();
        assert_eq!(none.matching.as_ref().unwrap().len(), PAGE as usize + 7);
        assert!(
            !none.matching.unwrap().contains(&3),
            "a pending download is genuine"
        );

        let cover = read_snapshot(&store, Some("Mega Drive"), ArtworkView::MissingCover).unwrap();
        assert_eq!(
            cover.matching.unwrap().iter().copied().collect::<Vec<_>>(),
            [2]
        );

        let incomplete = read_snapshot(&store, None, ArtworkView::Incomplete).unwrap();
        assert!(incomplete.matching.as_ref().unwrap().contains(&3));
        assert!(!incomplete.matching.unwrap().contains(&1));

        let any = read_snapshot(&store, None, ArtworkView::Any).unwrap();
        assert!(any.matching.is_none());
        assert_eq!(any.counts.total, games.len() as u64);
        assert_eq!(any.generation, 1);
    }

    #[test]
    fn percentages_round_and_an_empty_library_says_zero() {
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(1, 3), 33);
        assert_eq!(percent(2, 3), 67);
        assert_eq!(percent(5, 5), 100);
    }

    #[test]
    fn the_kind_line_keeps_console_pictures_apart_from_real_ones() {
        let line = kind_line(
            ArtKind::Cover,
            &KindCounts {
                local: 8,
                to_download: 1,
                placeholder: 2,
                absent: 1,
            },
            12,
        );
        assert!(line.starts_with("Covers: 8 of 12 on this computer (67%)"));
        assert!(line.contains("2 console picture only"));
    }
}
