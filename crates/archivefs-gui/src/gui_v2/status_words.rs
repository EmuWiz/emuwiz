//! The words behind a game's one status line: shared by the Library cards and
//! Game Details so both say the same thing. Pure: nothing here changes what
//! is called verified; it only decides which facts are worth a second phrase.

use super::library::Game;

/// Whether the catalogue (DAT) result is worth showing next to `status`.
/// "Not checked" says nothing, and "Verified" beside a "Verified" status is
/// the same fact twice; anything else ("No catalogue match", "Ambiguous
/// match", "Re-check needed", ...) is a different fact and stays visible.
pub(super) fn dat_adds_something(status: &str, dat: &str) -> bool {
    // While checks run both halves read "Checking…": once is enough.
    !(dat == "Not checked"
        || (dat == "Verified" && status == "Verified")
        || (dat == "Checking…" && status == "Checking…"))
}

/// The two facts behind the status, in plain words, for a hover text or
/// the line under the status in Game Details.
pub(super) fn hover(game: &Game) -> String {
    format!(
        "Identity: {}. Catalogue (DAT): {}.",
        game.identity_summary(),
        game.dat_identity_summary()
    )
}

#[cfg(test)]
mod tests {
    use super::dat_adds_something;

    #[test]
    fn a_repeated_or_empty_catalogue_half_is_dropped_and_a_real_difference_kept() {
        assert!(!dat_adds_something("Verified", "Not checked"));
        assert!(!dat_adds_something("Verified", "Verified"));
        assert!(!dat_adds_something("Not verified", "Not checked"));
        assert!(dat_adds_something("Verified", "No catalogue match"));
        assert!(dat_adds_something("Verified", "Ambiguous match"));
        assert!(dat_adds_something("Not verified", "Verified"));
        assert!(dat_adds_something("Verified", "Re-check needed"));
        assert!(!dat_adds_something("Checking…", "Checking…"));
    }
}
