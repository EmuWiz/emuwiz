//! The player's view of a retried installed-games refresh: a refresh that
//! failed because the library database was busy is tried again by itself;
//! when the retry works the Library loads again, and when every try failed
//! the person is told once, in one plain sentence.
use super::*;
use crate::gui_v2::installed_retry::{End, GAVE_UP};

#[test]
fn a_retry_that_worked_loads_the_library_again_without_a_message() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    assert!(app.load_job.is_none());

    app.installed_games_retry_ended(End::Refreshed);

    assert!(app.load_job.is_some(), "the Library is loaded again");
    assert!(
        app.notice
            .as_ref()
            .is_none_or(|notice| notice.message != GAVE_UP),
        "nothing is said when it worked"
    );
}

#[test]
fn a_retry_that_gave_up_says_so_once_in_one_plain_sentence() {
    let context = egui::Context::default();
    let mut app = fixture(&context);

    app.installed_games_retry_ended(End::GaveUp);

    let notice = app.notice.as_ref().expect("the person is told");
    assert_eq!(notice.message, GAVE_UP);
    assert_eq!(notice.message.matches('.').count(), 1, "one plain sentence");
    assert!(!notice.message.contains("database"), "{}", notice.message);
    assert!(app.load_job.is_none(), "nothing is loaded for a failure");
}
