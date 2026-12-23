use super::super::identity_review::{NoMatchReason, review_for};
use super::super::library::{IdentityContext, Library};
use super::*;

#[test]
fn verification_navigation_preserves_canonical_platform_and_never_mutates_identity() {
    let game = Game::from_archive(crate::gui_v2::tests::archive(1, "Fixture", Some("amiga")));
    assert_eq!(
        super::super::game_verification_guidance::Action::SelectDat.route(&game),
        Route::PlatformCheck("Amiga".into())
    );
    // Verify / Re-check this game read only this game, never the platform.
    for action in [
        super::super::game_verification_guidance::Action::Audit,
        super::super::game_verification_guidance::Action::Recheck,
    ] {
        assert_eq!(action.route(&game), Route::GameCheck(game.archive.id));
    }
    assert_eq!(
        setup_verification_route(Some("unknown future platform")),
        Route::Section(Section::Check)
    );
}

#[test]
fn guidance_says_what_a_check_does_and_what_is_missing() {
    let game = crate::gui_v2::tests::archive(1, "Fixture", Some("Amiga"));
    let library = Library::new(vec![game]);
    let context = IdentityContext::default();
    let mut review = review_for(&library.games[0], &context, None);
    review.state = ReviewState::NotCompared;
    let before = review.clone();
    let guidance = verification_guidance(&review);
    for text in ["No completed content check", "only this game's file"] {
        assert!(guidance.contains(text));
    }
    assert_eq!(review, before);
    review.state = ReviewState::NoData {
        reference_source_exists: true,
    };
    assert!(verification_guidance(&review).contains("There is none for this system yet"));
    review.state = ReviewState::NoMatch(NoMatchReason::NoUsableEvidence);
    let guidance = verification_guidance(&review);
    assert!(guidance.contains("unsupported or unavailable"));
    assert!(!guidance.contains("could not read enough of this file"));
}

#[test]
fn dat_setup_keeps_reviewed_platform_when_opening_verification() {
    assert_eq!(
        setup_verification_route(Some("amiga")),
        Route::PlatformCheck("Amiga".into())
    );
    assert_eq!(
        setup_verification_route(None),
        Route::Section(Section::Check)
    );
    assert_eq!(
        setup_verification_route(Some("unknown future platform")),
        Route::Section(Section::Check)
    );
}
