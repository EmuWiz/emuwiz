//! The saves of Blue's settings, in the order they were asked for.
//!
//! A save is asked for a moment after the last change and waits its turn
//! behind the other work, so closing EmuWiz may come first. Closing writes the
//! settings itself then, and a save still waiting never replaces them.
use super::backend::{Preferences, preferences_path, save_preferences};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
};

#[derive(Default)]
pub(super) struct PreferencesSaves {
    asked: AtomicU64,
    /// The latest one on disk.
    written: Mutex<u64>,
    /// Tests only: another file than the settings of the program.
    path: Option<PathBuf>,
}

/// One save that was asked for.
pub(super) struct PreferencesSave {
    order: Arc<PreferencesSaves>,
    number: u64,
    preferences: Preferences,
}

impl PreferencesSaves {
    #[cfg(test)]
    pub(super) fn at(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            ..Default::default()
        }
    }

    pub(super) fn ask(self: &Arc<Self>, preferences: Preferences) -> PreferencesSave {
        PreferencesSave {
            number: self.asked.fetch_add(1, Ordering::SeqCst) + 1,
            order: self.clone(),
            preferences,
        }
    }

    /// Whether a save that was asked for is not on disk.
    pub(super) fn waiting(&self) -> bool {
        let written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        *written < self.asked.load(Ordering::SeqCst)
    }
}

impl PreferencesSave {
    /// Does nothing when a later one is on disk already.
    pub(super) fn write(&self) -> Result<(), String> {
        let order = &self.order;
        let mut written = order.written.lock().unwrap_or_else(PoisonError::into_inner);
        if *written < self.number {
            let path = match &order.path {
                Some(path) => path.clone(),
                None => preferences_path()?,
            };
            save_preferences(&path, &self.preferences)?;
            *written = self.number;
        }
        Ok(())
    }
}
