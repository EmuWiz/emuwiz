use super::*;
use crate::gui_v2::identity_review::review_for;
use crate::gui_v2::tests::{frame, review_app, text};
use std::sync::Arc;

fn page(platform: &str, data_missing: bool) -> (egui::Context, App) {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Game", platform)]);
    if data_missing {
        Arc::make_mut(&mut app.library).identity_context.inventory = Some(Default::default());
    }
    app.router.current = crate::gui_v2::routes::Route::ReviewIdentity(1);
    (context, app)
}

fn shown(context: &egui::Context, app: &mut App) -> String {
    text(&frame(context, app, [1280.0, 900.0])).join("\n")
}

/// The one system whose list EmuWiz may download itself today.
const DOWNLOADED: &str = "Sharp X68000";

#[test]
fn a_missing_catalogue_offers_the_download_where_the_provider_allows_it() {
    let (context, mut app) = page(DOWNLOADED, true);
    let review = review_for(&app.library.games[0], &app.library.identity_context, None);
    assert!(matches!(
        review.state,
        ReviewState::NoData {
            reference_source_exists: true
        }
    ));
    let strings = shown(&context, &mut app);
    assert!(strings.contains(&get_label(DOWNLOADED)), "{strings}");
    assert!(strings.contains(&import_label(DOWNLOADED)), "{strings}");
}

#[test]
fn a_system_without_an_allowed_download_offers_the_import() {
    for platform in ["PSX", "GameCube", "Xbox", "SNES"] {
        assert_eq!(downloadable(platform), None, "{platform}");
        let (context, mut app) = page(platform, true);
        let strings = shown(&context, &mut app);
        assert!(!strings.contains(&get_label(platform)), "{strings}");
        assert!(strings.contains(&import_label(platform)), "{strings}");
    }
}

#[test]
fn a_game_never_compared_can_be_checked_from_the_same_page() {
    let (context, mut app) = page("SNES", false);
    let strings = shown(&context, &mut app);
    assert!(strings.contains(CHECK_NOW), "{strings}");
    assert!(!strings.contains(&get_label("SNES")), "{strings}");
}

#[test]
fn a_download_that_fails_says_why_and_leaves_the_button() {
    let (context, mut app) = page(DOWNLOADED, true);
    app.start_get_catalogue(1, || Err("offline".into()));
    let start = std::time::Instant::now();
    while app.review.get_catalogue.fetching.is_some() {
        assert!(start.elapsed().as_secs() < 30);
        app.poll_get_catalogue(&context);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let strings = shown(&context, &mut app);
    assert!(strings.contains("offline"), "{strings}");
    assert!(strings.contains(&get_label(DOWNLOADED)), "{strings}");
    assert!(app.game_dat_check.target.is_none(), "nothing was checked");
}

/// Every end of the check that saved nothing is said on the page.
#[test]
fn a_check_that_saved_no_answer_says_why() {
    use crate::gui_v2::game_dat_check::{Finished, State as Check};
    let ended = |finding| {
        Stage::Finished(Box::new(Finished {
            finding,
            totals: Default::default(),
            weak_storage: None,
            skipped: Vec::new(),
        }))
    };
    for (stage, said) in [
        (
            ended(Finding::NotChecked("Format not represented".into())),
            "Format not represented",
        ),
        (
            ended(Finding::NotChecked("Any reason".into())),
            "Any reason",
        ),
        (ended(Finding::NoMatch), "is not in the catalogue"),
        (ended(Finding::Ambiguous), "more than once"),
        (Stage::Failed("It broke".into()), "It broke"),
        (Stage::Choose, "No catalogue that is ready"),
    ] {
        let (context, mut app) = page("SNES", false);
        let target = Target::of(&app.library.games[0]);
        app.game_dat_check = Check::ended_by_itself(target, stage);
        app.poll_get_catalogue(&context);
        let strings = shown(&context, &mut app);
        assert!(strings.contains(said), "{said}: {strings}");
        assert!(strings.contains(CHECK_NOW), "{strings}");
    }
}

/// The catalogue arrives while another game is being checked.
#[test]
fn a_check_that_has_to_wait_for_another_says_so() {
    let (context, mut app) = page("SNES", false);
    app.game_dat_check.stage = Stage::Running("Reading".into());
    app.catalogue_entered(1, Ok(()));
    let strings = shown(&context, &mut app);
    assert!(strings.contains(OTHER_CHECK_RUNS), "{strings}");
}
