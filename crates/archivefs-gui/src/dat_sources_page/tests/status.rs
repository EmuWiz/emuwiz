//! The one status as this page makes it, and as it is drawn.
use super::super::*;
use super::{Fixture, rendered_text_contains};
use crate::workflow_status_view::{Identification, StatusUi, show};
use archivefs_core::dat::workflow_status::{
    GameCounts, HoldReason, Overall, Step, Work, WorkKind, WorkflowStatus,
};

fn draw(status: &WorkflowStatus) -> egui::FullOutput {
    egui::Context::default().run(egui::RawInput::default(), |context| {
        egui::CentralPanel::default().show(context, |ui| {
            show(ui, status, &mut StatusUi::default());
        });
    })
}

fn counted() -> Identification {
    Identification {
        games: Some(GameCounts {
            games: 1234,
            verified: 1000,
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn the_page_counts_on_a_worker_and_shows_no_zero_before_that() {
    let fixture = Fixture::new();
    let mut page = fixture.page();
    let before = page.workflow_status(counted());
    assert_eq!(before.overall, Overall::Counting);
    let drawn = draw(&before);
    assert!(rendered_text_contains(&drawn, "Catalogues: counting"));
    assert!(rendered_text_contains(
        &drawn,
        "Games: 1,234 in your library"
    ));

    let begun = Instant::now();
    while !page.poll_status_counts() {
        assert!(begun.elapsed().as_secs() < 30, "never counted");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(page.workflow_status(counted()).catalogues.is_some());
    // The same list is not counted a second time.
    assert!(!page.poll_status_counts());
    assert!(page.status_counts.job.is_none());
}

#[test]
fn a_list_that_cannot_be_read_says_so_and_offers_to_read_again() {
    let mut page = Fixture::new().page();
    page.load_error = Some("denied".into());
    let status = page.workflow_status(counted());
    assert_eq!(status.next_step(), Some(&Step::ReadAgain));
    let drawn = draw(&status);
    assert!(rendered_text_contains(&drawn, "could not be read"));
    assert!(rendered_text_contains(&drawn, "Read them again"));
}

#[test]
fn work_shows_its_numbers_and_a_pause_its_reason_and_button() {
    let page = Fixture::new().page();
    let working = page.workflow_status(Identification {
        work: Some(Work {
            kind: WorkKind::IdentifyingGames,
            done: 5,
            total: Some(20),
            at: None,
            can_cancel: true,
            stopping: false,
        }),
        ..counted()
    });
    let drawn = draw(&working);
    assert!(rendered_text_contains(&drawn, "Identifying games, 5 of 20"));
    assert!(rendered_text_contains(&drawn, "Pause"));

    let paused = page.workflow_status(Identification {
        hold: Some(HoldReason::GameRunning {
            game: "Sonic".into(),
        }),
        ..counted()
    });
    let drawn = draw(&paused);
    assert!(rendered_text_contains(
        &drawn,
        "paused while Sonic is running"
    ));
    assert!(rendered_text_contains(&drawn, "Identify now anyway"));
}
