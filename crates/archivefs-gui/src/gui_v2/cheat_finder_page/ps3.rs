//! The page's side of a Cheat Finder session on the player's own RPCS3
//! (PlayStation 3): what the look found and what the player chose. The
//! session itself is started by
//! `archivefs_core::cheat_finder::rpcs3_session::player::start_for_player`.

use std::path::PathBuf;

use archivefs_core::cheat_finder::rpcs3_session::player::{Look, Rpcs3Start};

/// Said before the player starts searching, never only after a find.
pub(super) const SESSION_ONLY: &str = "Most values found in PS3 games only last for this session.";

/// Said before the start, never only after it.
pub(super) const WITHOUT_SAVES: &str =
    "This session starts without your saves, and progress made in it isn't kept.";
/// Said with the saves choice.
pub(super) const WITH_SAVES: &str = "Copies of your saves of this game are used; your own saves are only read. Progress made in \
     the session isn't kept.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::gui_v2) struct Ps3Standalone {
    /// The game's program or its folder. Only read.
    pub content: PathBuf,
    /// Start without the player's saves.
    pub fresh: bool,
    /// The player has saves of this game to start from.
    pub has_saves: bool,
    /// Why a session cannot start, when it cannot.
    pub problem: Option<String>,
}

impl Ps3Standalone {
    /// A look at what is installed (a few small local folders, read only).
    pub(super) fn look_at_players(content: PathBuf) -> Self {
        Self::from_look(
            content.clone(),
            archivefs_core::cheat_finder::rpcs3_session::player::look(&content),
        )
    }

    pub(super) fn from_look(content: PathBuf, look: Result<Look, String>) -> Self {
        match look {
            Ok(look) => Self {
                content,
                fresh: !look.has_saves,
                has_saves: look.has_saves,
                problem: None,
            },
            Err(why) => Self {
                content,
                fresh: true,
                has_saves: false,
                problem: Some(why),
            },
        }
    }

    pub(super) fn look_again(self) -> Self {
        let fresh = self.fresh;
        let mut again = Self::look_at_players(self.content);
        again.fresh = fresh || !again.has_saves;
        again
    }

    pub(super) fn may_start(&self) -> bool {
        self.problem.is_none()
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
            has_saves,
        })
    }

    #[test]
    fn the_session_only_limit_is_said_before_searching() {
        assert!(
            SESSION_ONLY.starts_with("Most values found in PS3 games only last for this session")
        );
    }

    #[test]
    fn with_saves_they_are_the_default_and_the_text_says_what_happens() {
        let page = Ps3Standalone::from_look("/g".into(), found(true));
        assert!(!page.fresh && page.may_start());
        assert_eq!(page.saves_line(), WITH_SAVES);
        assert!(!page.start(false).fresh);
    }

    #[test]
    fn without_saves_the_text_says_so_before_the_start() {
        let page = Ps3Standalone::from_look("/g".into(), found(false));
        assert_eq!(page.saves_line(), WITHOUT_SAVES);
        assert!(page.start(false).fresh);
    }

    #[test]
    fn a_failed_look_blocks_the_start_with_its_reason() {
        let page = Ps3Standalone::from_look("/g".into(), Err("no firmware".into()));
        assert!(!page.may_start());
        assert_eq!(page.problem.as_deref(), Some("no firmware"));
    }
}
