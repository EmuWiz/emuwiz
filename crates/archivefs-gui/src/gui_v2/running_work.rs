//! Running work that is not a listed Activity job, in one place. The status
//! bar and the Activity page both read [`App::unlisted_work`], so they cannot
//! disagree about whether anything is running.

use super::App;

impl App {
    /// Plain-words lines for work that is running without an Activity job
    /// card: moves, an Undo, a rename preview or another change to the
    /// library, and the collection count. Empty when none is running.
    pub(super) fn unlisted_work(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(line) = self.library_work_line() {
            lines.push(line);
        }
        if self.auto_identify.counting_now() {
            lines.push("Counting your collection…".to_string());
        }
        lines
    }

    /// Listed jobs running now plus the unlisted work above.
    pub(super) fn running_work_count(&self) -> usize {
        self.activity.running() + self.unlisted_work().len()
    }
}
