//! A game that has just become verified gets its held artwork and metadata matches looked at
//! again, by the same rules as the search for missing covers. The work is
//! `get_artwork::catch_up`; this is only the window's side of it: which games, on a worker, and a
//! refresh of the artwork index when something was found.

use super::artwork_fill::LOOK_AGAIN;
use super::get_artwork::catch_up;
use super::library::Game;
use super::{App, library::Library};
use archivefs_core::metadata_engine::now_unix;
use std::collections::HashSet;
use std::sync::atomic::Ordering;

/// The games that have an exact catalogue match now and had none in the library before.
pub(super) fn newly_exact(was_exact: &HashSet<i64>, games: &[Game]) -> Vec<usize> {
    games
        .iter()
        .enumerate()
        .filter(|(_, game)| {
            game.dat_exact_hashes.is_some() && !was_exact.contains(&game.archive.id)
        })
        .map(|(index, _)| index)
        .collect()
}

/// The games of `library` that have an exact catalogue match, by id.
pub(super) fn exact_ids(library: &Library) -> HashSet<i64> {
    library
        .games
        .iter()
        .filter(|game| game.dat_exact_hashes.is_some())
        .map(|game| game.archive.id)
        .collect()
}

impl App {
    /// Called once a new library is in. The games are looked at when the
    /// pictures on hand have been gone through, so that no provider is asked
    /// for one that is here already.
    pub(super) fn catch_up_newly_verified(&mut self, was_exact: &HashSet<i64>) {
        let games = &self.library.games;
        self.artwork_fill.newly_verified.extend(
            newly_exact(was_exact, games)
                .into_iter()
                .map(|index| games[index].archive.id),
        );
    }

    fn start_catch_up(&mut self) {
        let fill = &mut self.artwork_fill;
        if fill
            .catching_up
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
            && let Some(worker) = fill.catching_up.take()
        {
            fill.left_over.0.extend(worker.join().unwrap_or_default());
            fill.left_over.1 = now_unix() + LOOK_AGAIN;
        }
        // A drive that is back, a new day, a provider that answers again.
        if !fill.left_over.0.is_empty() && now_unix() >= fill.left_over.1 {
            let left = std::mem::take(&mut fill.left_over.0);
            fill.newly_verified.extend(left);
        }
        // Never from a test: it reads the real profile and asks providers.
        if cfg!(test)
            || fill.newly_verified.is_empty()
            || !self.loaded
            || !self.library.settled()
            || fill.catching_up.is_some()
        {
            return;
        }
        let Some(index) = self
            .artwork
            .index
            .clone()
            .filter(|index| index.complete.load(Ordering::Acquire))
        else {
            return;
        };
        let due = std::mem::take(&mut fill.newly_verified);
        let library = self.library.clone();
        let done = self.catch_up_done.clone();
        let wake = self.catch_up_context.clone();
        fill.catching_up = Some(std::thread::spawn(move || {
            match catch_up(library, index, &due) {
                Ok((worked, left)) => {
                    if worked > 0 {
                        done.store(true, Ordering::Release);
                        wake.request_repaint();
                    }
                    left
                }
                Err(error) => {
                    log::warn!("held artwork matches were not looked at again: {error}");
                    due
                }
            }
        }));
    }

    /// The worker found something: the artwork index is made again.
    pub(super) fn catch_up_refresh_if_found(&mut self) {
        // "Resume" on the catch-up panel: every verified game is looked at.
        // Kept until the library is in, so that it is not lost on an empty one.
        if self.loaded && self.library.settled() && super::catch_up_panel::take_resume() {
            self.catch_up_newly_verified(&HashSet::new());
        }
        self.start_catch_up();
        if self.catch_up_done.swap(false, Ordering::AcqRel) {
            self.refresh_artwork_index();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::dat::library_identity_summary::LibraryItemHashes;

    fn game(id: i64, exact: bool) -> Game {
        let mut archive = archivefs_core::PersistedArchive {
            id,
            source_folder_id: 1,
            relative_path: "a.gba".into(),
            absolute_path: "/fixture/a.gba".into(),
            archive_kind: "direct_game_image".into(),
            display_name: "A".into(),
            normalized_name: "a".into(),
            size_bytes: Some(1),
            modified_time_unix_seconds: Some(1),
            platform: Some("Game Boy Advance".into()),
            platform_source: Some("fixture".into()),
            last_known_health: "pending".into(),
            last_seen_at: "fixture".into(),
            last_verified_missing_at: None,
            identity_report: None,
        };
        archive.id = id;
        let mut game = Game::from_archive(archive);
        game.dat_exact_hashes = exact.then(LibraryItemHashes::default);
        game
    }

    #[test]
    fn only_games_that_became_verified_since_the_last_library_are_passed_on() {
        let before: HashSet<i64> = [1].into_iter().collect();
        let games = vec![game(1, true), game(2, true), game(3, false)];
        assert_eq!(newly_exact(&before, &games), vec![1]);
        assert!(newly_exact(&HashSet::from([1, 2]), &games).is_empty());
    }
}
