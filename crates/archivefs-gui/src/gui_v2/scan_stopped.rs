//! What the window says when a scan was stopped with Cancel.
//!
//! A stopped scan keeps everything it had already saved. The sentence is
//! built from the scan's own summary and claims nothing the summary does not
//! show: "Nothing was removed" is only said when the scan marked no game as
//! missing, and no number is given when the scan left no summary.
use super::job_card::count;
use archivefs_core::ScanRunCounts;

const AGAIN: &str = "Search for Games again to carry on.";

/// What a scan had already saved when it was stopped, by its own summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StoppedScan {
    /// Games added, and games marked as missing because a folder the scan
    /// finished no longer holds them. `None` when the scan left no summary.
    counted: Option<(u64, u64)>,
}

impl StoppedScan {
    pub(super) fn of(counts: Option<&ScanRunCounts>) -> Self {
        let whole = |value: i64| u64::try_from(value).unwrap_or(0);
        Self {
            counted: counts
                .map(|counts| (whole(counts.archives_added), whole(counts.archives_missing))),
        }
    }

    /// The sentence for the person who pressed Cancel.
    pub(super) fn sentence(self) -> String {
        let Some((added, missing)) = self.counted else {
            return "Scan stopped.".to_string();
        };
        let added = match added {
            0 => None,
            1 => Some("1 game was already added and is kept.".to_string()),
            more => Some(format!(
                "{} games were already added and are kept.",
                count(more)
            )),
        };
        let missing = match missing {
            0 => None,
            1 => Some("1 game that is no longer in its folder was marked as missing.".to_string()),
            more => Some(format!(
                "{} games that are no longer in their folders were marked as missing.",
                count(more)
            )),
        };
        match (added, missing) {
            (None, None) => "Scan stopped. Nothing was added or removed.".to_string(),
            (Some(added), None) => format!("Scan stopped. {added} Nothing was removed. {AGAIN}"),
            (None, Some(missing)) => format!("Scan stopped. Nothing was added. {missing} {AGAIN}"),
            (Some(added), Some(missing)) => format!("Scan stopped. {added} {missing} {AGAIN}"),
        }
    }
}

/// What is said about a scan that has ended: the sentence above for a scan
/// stopped with Cancel, nothing for a scan that ran to its end, and nothing
/// for a paused scan, which has its own line with Resume.
pub(super) fn said(stopped: Option<StoppedScan>, paused: bool) -> Option<String> {
    stopped.filter(|_| !paused).map(StoppedScan::sentence)
}

/// The sentence as the window's notice: something done, not a problem.
pub(super) fn notice(sentence: String) -> super::Notice {
    super::Notice {
        message: sentence,
        done: true,
        technical: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui_v2::{
        activity::{Activity, CancelPolicy, Phase},
        routes::Route,
    };

    fn stopped(added: i64, missing: i64) -> StoppedScan {
        StoppedScan::of(Some(&ScanRunCounts {
            archives_added: added,
            archives_missing: missing,
            ..ScanRunCounts::default()
        }))
    }

    #[test]
    fn a_stopped_scan_says_how_many_games_it_had_added_and_that_they_are_kept() {
        assert_eq!(
            stopped(1_204, 0).sentence(),
            "Scan stopped. 1,204 games were already added and are kept. Nothing was removed. \
             Search for Games again to carry on."
        );
        assert_eq!(
            stopped(1, 0).sentence(),
            "Scan stopped. 1 game was already added and is kept. Nothing was removed. Search \
             for Games again to carry on."
        );
    }

    #[test]
    fn a_stopped_scan_that_added_nothing_says_nothing_was_added_or_removed() {
        assert_eq!(
            stopped(0, 0).sentence(),
            "Scan stopped. Nothing was added or removed."
        );
    }

    #[test]
    fn nothing_was_removed_is_never_said_when_games_were_marked_as_missing() {
        assert_eq!(
            stopped(12, 3).sentence(),
            "Scan stopped. 12 games were already added and are kept. 3 games that are no longer \
             in their folders were marked as missing. Search for Games again to carry on."
        );
        assert_eq!(
            stopped(0, 1).sentence(),
            "Scan stopped. Nothing was added. 1 game that is no longer in its folder was marked \
             as missing. Search for Games again to carry on."
        );
        for scan in [stopped(12, 3), stopped(0, 1)] {
            assert!(!scan.sentence().contains("Nothing was removed"));
            assert!(!scan.sentence().contains("or removed"));
        }
    }

    #[test]
    fn a_stopped_scan_without_a_summary_gives_no_number() {
        assert_eq!(StoppedScan::of(None).sentence(), "Scan stopped.");
    }

    #[test]
    fn only_a_scan_stopped_with_cancel_is_said_to_have_stopped() {
        assert_eq!(
            said(Some(stopped(2, 0)), false).as_deref(),
            Some(
                "Scan stopped. 2 games were already added and are kept. Nothing was removed. \
                 Search for Games again to carry on."
            )
        );
        // A paused scan has its own line with Resume.
        assert_eq!(said(Some(stopped(2, 0)), true), None);
        // A scan that ran to its end did not stop.
        assert_eq!(said(None, false), None);
    }

    #[test]
    fn the_stopped_sentence_is_a_notice_that_is_not_a_problem() {
        let shown = notice(stopped(0, 0).sentence());
        assert_eq!(shown.message, "Scan stopped. Nothing was added or removed.");
        assert!(shown.done);
        assert!(shown.technical.is_empty());
    }

    #[test]
    fn after_a_stopped_scan_nothing_is_running_so_the_status_bar_is_ready_again() {
        let mut activity = Activity::default();
        let id = activity.queue_with(
            crate::gui_v2::scan_history::SCAN_JOB_TITLE,
            Route::Home,
            CancelPolicy::AfterCurrentStep,
        );
        activity.start(id);
        activity.jobs[&id].request_cancel();
        assert_eq!((activity.running(), activity.queued()), (1, 0));

        let sentence = stopped(3, 0).sentence();
        activity.finish(id, sentence.clone(), None);
        let job = &activity.jobs[&id];
        assert_eq!(job.phase, Phase::Cancelled);
        assert_eq!(job.status_label(), "Stopped");
        assert_eq!(job.summary, sentence);
        // Nothing runs and nothing waits: the status bar shows its "Ready" line.
        assert_eq!((activity.running(), activity.queued()), (0, 0));
    }
}
