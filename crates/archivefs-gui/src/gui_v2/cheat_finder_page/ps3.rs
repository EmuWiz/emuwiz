//! The page's side of a Cheat Finder session on the player's own RPCS3
//! (PlayStation 3): what the look found and what the player chose. The
//! session itself is started by
//! `archivefs_core::cheat_finder::rpcs3_session::player::start_for_player`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use archivefs_core::cheat_finder::rpcs3_session::player::{Look, Rpcs3Start};

/// Said before the player starts searching, never only after a find.
pub(super) const SESSION_ONLY: &str = "Values found in PS3 games only last for this session.";

/// Said before the start, never only after it.
pub(super) const WITHOUT_SAVES: &str =
    "This session starts without your saves, and progress made in it isn't kept.";
/// Said with the saves choice.
pub(super) const WITH_SAVES: &str = "Copies of your saves of this game are used; your own saves are only read. Progress made in \
     the session isn't kept.";

type Looked = Result<Look, String>;

/// Set while a look is being made.
static LOOK_RUNNING: AtomicBool = AtomicBool::new(false);

struct Release;

impl Drop for Release {
    fn drop(&mut self) {
        LOOK_RUNNING.store(false, Ordering::Release);
    }
}

/// A look that is still being made on its own thread.
#[derive(Debug, Clone)]
pub(in crate::gui_v2) struct Looking {
    answer: Arc<OnceLock<Looked>>,
}

impl PartialEq for Looking {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.answer, &other.answer)
    }
}

impl Eq for Looking {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::gui_v2) struct Ps3Standalone {
    /// The game's program or its folder. Only read.
    pub content: PathBuf,
    /// Start without the player's saves.
    pub fresh: bool,
    /// The player has saves of this game to start from.
    pub has_saves: bool,
    /// The player's RPCS3 has an update of this game, which a session does
    /// not run. Said before the start.
    pub update_installed: bool,
    /// A start with a window takes several minutes.
    pub long_start: bool,
    /// PS3 session folders a crash left that EmuWiz will not clear itself.
    pub leftover: Option<String>,
    /// Why a session cannot start, when it cannot.
    pub problem: Option<String>,
    /// The look is still being made: it reads the game's drive, so it never
    /// runs on the window's thread.
    pub looking: Option<Looking>,
}

impl Ps3Standalone {
    /// Starts looking with `look`, on its own thread (never the window's:
    /// the game may be on a slow or remote drive).
    pub(super) fn look(content: PathBuf, look: impl FnOnce() -> Looked + Send + 'static) -> Self {
        // One look at a time: a look that hangs on a slow drive is not
        // followed by another that hangs too.
        if LOOK_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            let mut page = Self::from_look(
                content,
                Err("The first look at your RPCS3 and this game is still running. Check again in a moment"
                    .into()),
            );
            page.fresh = false;
            return page;
        }
        let answer = Arc::new(OnceLock::new());
        let slot = Arc::clone(&answer);
        let started = std::thread::Builder::new()
            .name("cheat-finder-ps3-look".into())
            .spawn(move || {
                let _release = Release;
                let _ = slot.set(look());
            });
        if started.is_err() {
            LOOK_RUNNING.store(false, Ordering::Release);
        }
        let mut page = Self::from_look(content, Err(String::new()));
        page.fresh = false;
        match started {
            Ok(_) => {
                page.problem = None;
                page.looking = Some(Looking { answer });
            }
            Err(_) => {
                page.problem = Some("EmuWiz could not look at what is installed".into());
            }
        }
        page
    }

    /// The look at the player's RPCS3 and the game (read only).
    pub(super) fn look_at_players(content: PathBuf) -> Self {
        let path = content.clone();
        Self::look(content, move || {
            archivefs_core::cheat_finder::rpcs3_session::player::look(&path)
        })
    }

    /// Takes the look's answer once it is in. Never waits.
    pub(super) fn poll(&mut self) {
        let Some(looked) = self.looking.as_ref().and_then(|l| l.answer.get().cloned()) else {
            return;
        };
        let fresh = self.fresh;
        *self = Self::from_look(self.content.clone(), looked);
        self.fresh = fresh || !self.has_saves;
    }

    pub(super) fn from_look(content: PathBuf, look: Result<Look, String>) -> Self {
        match look {
            Ok(look) => Self {
                content,
                fresh: !look.has_saves,
                has_saves: look.has_saves,
                update_installed: look.update_installed,
                long_start: look.long_start,
                leftover: look.leftover.clone(),
                problem: None,
                looking: None,
            },
            Err(why) => Self {
                content,
                fresh: true,
                has_saves: false,
                update_installed: false,
                long_start: false,
                leftover: None,
                problem: Some(why),
                looking: None,
            },
        }
    }

    pub(super) fn look_again(self) -> Self {
        let fresh = self.fresh;
        let mut again = Self::look_at_players(self.content);
        again.fresh = fresh;
        again
    }

    pub(super) fn may_start(&self) -> bool {
        self.problem.is_none() && self.looking.is_none()
    }

    /// The text that goes with the player's choice.
    pub(super) fn saves_line(&self) -> &'static str {
        if self.fresh || !self.has_saves {
            WITHOUT_SAVES
        } else {
            WITH_SAVES
        }
    }

    pub(super) fn start(&self, test_display: bool) -> Rpcs3Start {
        Rpcs3Start {
            blind: false,
            fresh: self.fresh || !self.has_saves,
            test_graphics: test_display,
            test_silent: false,
            title_id: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(has_saves: bool) -> Result<Look, String> {
        Ok(Look {
            title_id: "NPEB00526".into(),
            update_installed: false,
            long_start: false,
            leftover: None,
            has_saves,
        })
    }

    #[test]
    fn the_session_only_limit_is_said_before_searching() {
        assert!(SESSION_ONLY.starts_with("Values found in PS3 games only last for this session"));
    }

    #[test]
    fn with_saves_they_are_the_default_and_the_text_says_what_happens() {
        let page = Ps3Standalone::from_look("/g".into(), found(true));
        assert!(!page.fresh && page.may_start());
        assert_eq!(page.saves_line(), WITH_SAVES);
        assert!(!page.start(false).fresh);
    }

    #[test]
    fn an_installed_update_is_known_before_the_start() {
        let look = Ok(Look {
            title_id: "NPEB00526".into(),
            update_installed: true,
            long_start: false,
            leftover: None,
            has_saves: false,
        });
        assert!(Ps3Standalone::from_look("/g".into(), look).update_installed);
    }

    #[test]
    fn without_saves_the_text_says_so_before_the_start() {
        let page = Ps3Standalone::from_look("/g".into(), found(false));
        assert_eq!(page.saves_line(), WITHOUT_SAVES);
        assert!(page.start(false).fresh);
    }

    #[test]
    fn the_look_answers_from_its_own_thread_and_the_start_waits_for_it() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let mut page = Ps3Standalone::look("/g".into(), move || {
            let _ = wait.recv();
            found(true)
        });
        assert!(page.looking.is_some() && !page.may_start());
        // Reopening while the first look hangs does not start a second.
        let second = Ps3Standalone::look("/g".into(), || panic!("a second look was started"));
        assert!(second.looking.is_none() && !second.may_start());
        assert!(
            second
                .problem
                .as_deref()
                .is_some_and(|p| p.contains("still running"))
        );
        page.poll();
        assert!(
            page.looking.is_some(),
            "no answer yet, and poll did not wait"
        );
        go.send(()).unwrap();
        for _ in 0..200 {
            page.poll();
            if page.looking.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(page.looking.is_none() && page.may_start() && page.has_saves);
    }

    #[test]
    fn a_failed_look_blocks_the_start_with_its_reason() {
        let page = Ps3Standalone::from_look("/g".into(), Err("no firmware".into()));
        assert!(!page.may_start());
        assert_eq!(page.problem.as_deref(), Some("no firmware"));
    }
}
