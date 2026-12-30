//! The Game Library's view of artwork coverage: which games lack which
//! pictures, counted and selected from the shared coverage store. Reading the
//! store touches the disk, so [`read_snapshot`] belongs on a worker; the page
//! only holds the finished [`Snapshot`].

use std::collections::HashSet;
use std::sync::Arc;

use eframe::egui;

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
    (part * 100 + total / 2).checked_div(total).unwrap_or(0)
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

/// What "Get Missing Artwork" would act on, widest last. The first that
/// applies is the default; the player can pick another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    SelectedGames,
    FilteredResults,
    ThisSystem,
    EntireLibrary,
}

impl Scope {
    pub fn label(self, count: usize) -> String {
        match self {
            Self::SelectedGames => format!("the {count} selected games"),
            Self::FilteredResults => format!("the {count} games shown"),
            Self::ThisSystem => "this whole system".to_string(),
            Self::EntireLibrary => "the entire library".to_string(),
        }
    }

    pub fn default_for(selected: usize, filtered: bool, system: bool) -> Self {
        if selected > 0 {
            Self::SelectedGames
        } else if filtered {
            Self::FilteredResults
        } else if system {
            Self::ThisSystem
        } else {
            Self::EntireLibrary
        }
    }
}

/// What the page keeps between frames. The reading itself runs on a worker.
#[derive(Default)]
pub(super) struct State {
    pub view: ArtworkView,
    pub snapshot: Option<Snapshot>,
    pub error: Option<String>,
    asked: Option<(ArtworkView, Option<String>, std::time::Instant)>,
    pending: Option<std::sync::mpsc::Receiver<Reply>>,
}

type Reply = (ArtworkView, Option<String>, Result<Snapshot, String>);

/// The counts are read again after this long, so they follow artwork
/// arriving while the page is open.
const REFRESH: std::time::Duration = std::time::Duration::from_secs(5);

impl State {
    /// Starts a worker read when the view or system changed, or the last one
    /// is old. Never reads on the calling thread.
    pub fn ask(&mut self, context: &egui::Context, system: Option<String>) {
        if self.pending.is_some() {
            return;
        }
        let stale = self.asked.as_ref().is_none_or(|(view, asked_system, at)| {
            *view != self.view || *asked_system != system || at.elapsed() >= REFRESH
        });
        if !stale {
            context.request_repaint_after(REFRESH);
            return;
        }
        let view = self.view;
        self.asked = Some((view, system.clone(), std::time::Instant::now()));
        let (sender, receiver) = std::sync::mpsc::channel();
        self.pending = Some(receiver);
        let context = context.clone();
        super::backend::spawn_worker(move || {
            let result = archivefs_core::metadata_engine::runner::engine_root()
                .and_then(|root| CoverageStore::open(&root))
                .and_then(|store| read_snapshot(&store, system.as_deref(), view));
            let _ = sender.send((view, system, result));
            context.request_repaint();
        });
    }

    /// Takes a finished read. True when it answers what is asked now.
    pub fn take(&mut self, system: Option<&str>) -> bool {
        let Some(receiver) = self.pending.take() else {
            return false;
        };
        match receiver.try_recv() {
            Ok((view, asked_system, result)) => {
                if view != self.view || asked_system.as_deref() != system {
                    // The player moved on; the next ask reads the new one.
                    self.asked = None;
                    return false;
                }
                match result {
                    Ok(snapshot) => {
                        self.error = None;
                        self.snapshot = Some(snapshot);
                        true
                    }
                    Err(error) => {
                        self.error = Some(error);
                        false
                    }
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.pending = Some(receiver);
                false
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => false,
        }
    }
}

impl super::App {
    /// Keeps the artwork view's id set and counts current. Called every
    /// frame; the store is read only on a worker.
    pub(super) fn artwork_coverage_poll(&mut self) {
        let system = (!self.filter.platform.is_empty()).then(|| self.filter.platform.clone());
        // The read is started by the strip, only while the Library shows it.
        if self.artwork_coverage.take(system.as_deref()) {
            let matching = self
                .artwork_coverage
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.matching.clone());
            self.set_artwork_matching(matching);
        } else if self.artwork_coverage.view == ArtworkView::Any {
            self.set_artwork_matching(None);
        }
    }

    fn set_artwork_matching(&mut self, matching: Option<Arc<HashSet<i64>>>) {
        if self.filter.artwork_matching == matching {
            return;
        }
        self.filter.artwork_matching = matching;
        // List the games again; not a choice of the player's.
        self.filter_generation += 1;
        self.filter_dirty = Some(std::time::Instant::now());
    }

    /// One compact strip: the artwork view, the counts and what Get Missing
    /// Artwork would act on.
    pub(super) fn artwork_coverage_strip(&mut self, ui: &mut egui::Ui, shown: usize) {
        use crate::ui::theme;
        let selected = self.library_selection.ids().count();
        let system = (!self.filter.platform.is_empty()).then(|| self.filter.platform.clone());
        let filtered = self.artwork_coverage.view != ArtworkView::Any;
        self.artwork_coverage.ask(ui.ctx(), system.clone());
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Artwork").strong());
            let before = self.artwork_coverage.view;
            egui::ComboBox::from_id_salt("artwork_coverage_view")
                .selected_text(self.artwork_coverage.view.label())
                .show_ui(ui, |ui| {
                    for choice in ArtworkView::ALL {
                        ui.selectable_value(&mut self.artwork_coverage.view, choice, choice.label());
                    }
                });
            if self.artwork_coverage.view != before {
                self.artwork_coverage.snapshot = None;
                self.artwork_coverage.asked = None;
            }
            let secondary = |text: String| {
                egui::RichText::new(text)
                    .size(theme::METADATA_SIZE)
                    .color(theme::SECONDARY_TEXT)
            };
            match (&self.artwork_coverage.snapshot, &self.artwork_coverage.error) {
                (_, Some(error)) => {
                    ui.label(secondary(format!("Artwork counts unavailable: {error}")));
                }
                (None, None) => {
                    ui.label(secondary("Counting artwork…".to_string()));
                }
                (Some(snapshot), None) if snapshot.counts.total == 0 => {
                    ui.label(secondary(
                        "Artwork has not been measured yet; counts appear as it is checked."
                            .to_string(),
                    ));
                }
                (Some(snapshot), None) => {
                    let counts = &snapshot.counts;
                    let total = counts.total;
                    ui.label(secondary(format!(
                        "{} of {} games have no real artwork at all ({}%) · {} are missing something",
                        counts.no_artwork,
                        total,
                        percent(counts.no_artwork, total),
                        counts.incomplete,
                    )));
                    for (kind, kind_counts) in ArtKind::ALL.iter().zip(&counts.kinds) {
                        ui.label(secondary(kind_line(*kind, kind_counts, total)));
                    }
                }
            }
            let scope = Scope::default_for(selected, filtered, system.is_some());
            let count = if scope == Scope::SelectedGames { selected } else { shown };
            // The artwork job is EXCALIBUR's; until it is connected the
            // button says what it will act on and stays off.
            ui.add_enabled(
                false,
                egui::Button::new(format!("Get Missing Artwork for {}", scope.label(count))),
            )
            .on_disabled_hover_text(
                "Coming with the artwork job: it will use artwork already on this computer \
                 and cached matches first, and show progress here.",
            );
        });
    }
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
