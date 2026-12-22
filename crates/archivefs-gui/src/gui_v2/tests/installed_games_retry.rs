//! The player's view of a retried installed-games refresh: a refresh that
//! failed because the library database was busy is tried again by itself;
//! when the retry works the Library loads again, and when every try failed
//! the person is told once, in one plain sentence.
use super::*;
use crate::gui_v2::installed_retry::{End, GAVE_UP};

#[test]
fn a_retry_that_worked_while_a_load_is_running_is_kept_for_after_it() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // The refresh failed inside a load that is still running when the retry
    // succeeds.
    app.load_job = Some(7);

    app.installed_games_retry_ended(End::Refreshed);

    assert!(app.library_reload_wanted, "the reload is asked for");
    assert_eq!(app.load_job, Some(7), "the running load is left alone");
    assert!(
        app.notice
            .as_ref()
            .is_none_or(|notice| notice.message != GAVE_UP),
        "nothing is said when it worked"
    );
    assert!(!app.library_reload_due(false), "not while the load runs");
    assert!(app.library_reload_wanted, "the request is kept");

    app.load_job = None;
    assert!(app.library_reload_due(false), "served once the load ended");
    assert!(!app.library_reload_wanted);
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
