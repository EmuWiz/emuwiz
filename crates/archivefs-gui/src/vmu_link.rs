//! The one place a running Flycast launch hands its live-VMU listener to the
//! VMU window, and where a "the live screen is off for this game" reason is
//! kept for the page to say plainly.
//!
//! The launch starts the listener first, adds Flycast's live-screen switches
//! only if it started, and stops it when the game ends by clearing this slot.
//! The window reads the slot every frame and attaches or detaches to match.
//! When the companion is turned off, nothing here is touched and a Flycast
//! launch is exactly as before.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use archivefs_core::vmu_live::{FIRST_PORT, StartError, VmuListener};

static ENABLED: AtomicBool = AtomicBool::new(true);
static SLOT: Mutex<Option<Arc<VmuListener>>> = Mutex::new(None);
static NOTE: Mutex<Option<String>> = Mutex::new(None);
static GAME: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

/// Remembers which game file the running launch started, so the window can
/// show that game's own save picture while nothing is live.
pub(crate) fn set_game(path: std::path::PathBuf) {
    *GAME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(path);
}

pub(crate) fn game() -> Option<std::path::PathBuf> {
    GAME.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

static PREFERENCE_READ: std::sync::Once = std::sync::Once::new();

/// The player's choice is one empty file in EmuWiz's settings folder: there
/// means off, absent means on (the default). Never read or written by tests.
fn off_marker() -> Option<std::path::PathBuf> {
    if cfg!(test) {
        return None;
    }
    archivefs_core::app_dirs::config_dir()
        .ok()
        .map(|folder| folder.join("live-vmu-off"))
}

/// Whether the live VMU companion is on. On by default; a saved "off" is read
/// once, the first time anything asks.
pub(crate) fn enabled() -> bool {
    PREFERENCE_READ.call_once(|| {
        if off_marker().is_some_and(|marker| marker.is_file()) {
            ENABLED.store(false, Ordering::Relaxed);
        }
    });
    ENABLED.load(Ordering::Relaxed)
}

/// Turns the companion on or off, and remembers it. Off leaves every Flycast
/// launch exactly as it was.
pub(crate) fn set_enabled(on: bool) {
    let _ = enabled();
    ENABLED.store(on, Ordering::Relaxed);
    if let Some(marker) = off_marker() {
        if on {
            let _ = std::fs::remove_file(&marker);
        } else if let Some(folder) = marker.parent() {
            let _ = std::fs::create_dir_all(folder);
            let _ = std::fs::write(&marker, b"");
        }
    }
}

/// What a launch found when it tried to listen.
pub(crate) enum Outcome {
    /// The companion is off: launch exactly as before, say nothing.
    Off,
    /// Listening: add the live-screen switches.
    Listening,
    /// Could not listen: launch without the switches and show the reason.
    Unavailable,
}

/// Starts the listener for one launch. Replaces any earlier one.
pub(crate) fn start_for_launch() -> Outcome {
    if !enabled() {
        clear();
        return Outcome::Off;
    }
    match VmuListener::start(FIRST_PORT) {
        Ok(listener) => {
            set(Some(Arc::new(listener)), None);
            Outcome::Listening
        }
        Err(error) => {
            set(None, Some(unavailable_text(&error)));
            Outcome::Unavailable
        }
    }
}

fn unavailable_text(error: &StartError) -> String {
    format!("The live VMU screen is off for this game: {error}")
}

fn set(listener: Option<Arc<VmuListener>>, note: Option<String>) {
    *SLOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = listener;
    *NOTE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = note;
}

/// Stops listening (the game closed, or it never started).
pub(crate) fn clear() {
    *GAME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    set(None, None);
}

/// The running listener, if any, for the window to show.
pub(crate) fn current() -> Option<Arc<VmuListener>> {
    SLOT.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Why the live screen is off for the game being launched, if it is.
pub(crate) fn note() -> Option<String> {
    NOTE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test: the slot is process-wide, so the cases run in order.
    #[test]
    fn a_taken_port_is_said_plainly_and_off_or_clearing_leaves_nothing_behind() {
        clear();
        assert!(current().is_none() && note().is_none());

        // A taken port: launch without the switches and say why.
        let held = VmuListener::start(0).expect("a free port to hold");
        let error = VmuListener::start(held.port())
            .err()
            .expect("the port is held");
        assert_eq!(error, StartError::PortInUse(held.port()));
        let text = unavailable_text(&error);
        assert!(text.contains("live VMU screen is off"), "{text}");
        set(None, Some(text.clone()));
        assert_eq!(note().as_deref(), Some(text.as_str()));
        assert!(current().is_none());

        // Clearing removes both the listener and the note.
        set(Some(Arc::new(held)), None);
        assert!(current().is_some());
        clear();
        assert!(current().is_none() && note().is_none());

        // Off: nothing is started and nothing is left behind.
        set_enabled(false);
        assert!(matches!(start_for_launch(), Outcome::Off));
        assert!(current().is_none() && note().is_none());
        set_enabled(true);
    }
}
