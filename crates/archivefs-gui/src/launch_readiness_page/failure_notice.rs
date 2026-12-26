//! Why a RetroArch launch failed, in Daedalus's words.
//!
//! Read-only. The notice is decided by `archivefs_core::daedalus` from the
//! output and exit status EmuWiz itself captured, the moment the launch is
//! seen to end. Nothing is read from disk, nothing is recorded, and no
//! repair is offered: the next step is something a person can check.

use super::LaunchExitReport;
use crate::ui::components as widgets;
use eframe::egui;

/// What Daedalus says about a launch that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FailureNotice {
    pub(crate) headline: String,
    pub(crate) lines: Vec<String>,
    pub(crate) next_step: Option<String>,
}

impl FailureNotice {
    /// The notice for one ended launch, from its exit report. `None` when
    /// there is no report or Daedalus does not call the launch failed.
    pub(super) fn of_exit(report: Option<&LaunchExitReport>) -> Option<Self> {
        use archivefs_core::daedalus::{
            notice::NoticeLevel, process, redact::Redactor, retroarch, session,
        };
        let report = report?;
        let notice = session::notice_from_output(
            retroarch::EMULATOR,
            "RetroArch",
            process::exit_outcome(&report.status),
            Some(report.stderr.as_slice()),
            &Redactor::for_current_user(),
        );
        (notice.level == NoticeLevel::LaunchFailed).then_some(Self {
            headline: notice.headline,
            lines: notice.lines,
            next_step: notice.next_step,
        })
    }

    /// The notice as one plain sentence for Game Details: the headline, then
    /// what was found. Daedalus words it; it holds no raw program output.
    pub(crate) fn plain_sentence(&self) -> String {
        std::iter::once(self.headline.as_str())
            .chain(self.lines.iter().map(String::as_str))
            .map(|part| part.trim().trim_end_matches('.'))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(". ")
            + "."
    }

    /// Draws the notice. It owns no button and changes nothing.
    pub(super) fn show(&self, ui: &mut egui::Ui, tone: widgets::StatusTone) {
        widgets::banner(ui, &self.headline, &self.lines.join("\n"), tone);
        if let Some(next_step) = &self.next_step {
            ui.small(next_step);
        }
    }
}
