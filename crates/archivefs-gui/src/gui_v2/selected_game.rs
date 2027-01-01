//! The one selected game every page shares.
//!
//! The holder is `App::active_game` ("Working on: <game>"): opening a game,
//! or a page for a game, sets it. Pages that are about one game (the Mods
//! workshop, Cheats Centre, Research Centre, the Museum) read and set it
//! here and keep no picked game of their own, so moving between them never
//! asks for the same game again. A page that cannot work with the selected
//! game's system says so and leaves the selection as it is.

use super::App;

/// What a page remembers to learn that the selection changed since it last
/// looked: see [`App::selected_game_changed`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Seen(Option<Option<i64>>);

/// Whether `now` differs from what `seen` holds; `seen` then holds `now`.
/// The first look counts as a change, so a page loads for the game it opens on.
pub(super) fn changed(seen: &mut Seen, now: Option<i64>) -> bool {
    let changed = seen.0 != Some(now);
    seen.0 = Some(now);
    changed
}

impl App {
    /// The selected game, when it is still in the library. One that left the
    /// library is forgotten; before the library is read nothing is known.
    pub(super) fn selected_game(&mut self) -> Option<i64> {
        let id = self.active_game?;
        if self.library.game(id).is_none() {
            if self.loaded {
                self.active_game = None;
            }
            return None;
        }
        self.active_game
    }

    /// Makes `game` the selected game for every page.
    pub(super) fn select_game(&mut self, game: i64) {
        self.active_game = Some(game);
    }

    /// No game is selected any more ("Not this game").
    pub(super) fn clear_selected_game(&mut self) {
        self.active_game = None;
    }

    /// True once after each change of the selection, per page: the page
    /// keeps a [`Seen`] and reloads what it shows when this says so.
    pub(super) fn selected_game_changed(&mut self, seen: &mut Seen) -> bool {
        let now = self.selected_game();
        changed(seen, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_hears_of_each_change_once() {
        let mut seen = Seen::default();
        assert!(changed(&mut seen, None), "the first look loads the page");
        assert!(!changed(&mut seen, None));
        assert!(changed(&mut seen, Some(4)));
        assert!(!changed(&mut seen, Some(4)));
        assert!(changed(&mut seen, Some(9)));
        assert!(changed(&mut seen, None), "clearing is a change too");
    }
}
