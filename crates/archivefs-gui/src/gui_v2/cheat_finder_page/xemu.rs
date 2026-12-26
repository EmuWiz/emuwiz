//! The page's side of a Cheat Finder session on the player's own xemu
//! (original Xbox): what the page found and what the player chose.
//!
//! Like the PCSX2 state beside it, the look at what is installed reads
//! files, so it runs on a thread of its own and never on the interface
//! thread. The session itself is started by
//! `archivefs_core::cheat_finder::xemu_session::player::start_for_player`.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use archivefs_core::cheat_finder::xemu_session::player::XemuStart;
use archivefs_core::patch_manager::{
    XemuInstallationType, XemuProfile, XemuProfileDiscovery, discover_xemu_profiles,
};

/// One xemu installation EmuWiz found, by its settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::gui_v2) struct XemuInstall {
    pub label: String,
    /// xemu's own settings file: the player's choice is kept by it.
    pub config: PathBuf,
    /// The Flatpak: never chosen without the player asking for it.
    pub flatpak: bool,
    /// A session can start on it: xemu and its settings were found.
    pub usable: bool,
    /// For an installation that cannot be used: why, in EmuWiz's words.
    pub why_not: String,
    /// The copy Play starts, chosen in Emulator Setup: the session uses
    /// this one (even the Flatpak) and no other.
    pub play: bool,
}

/// What a look found: the installations, and whether EmuWiz holds the blank
/// hard disk a fresh game needs.
type Looked = Result<(Vec<XemuInstall>, bool), String>;

/// A look at the player's xemu running on its own thread, and the
/// installation the player had chosen before it began.
#[derive(Debug, Clone)]
pub(in crate::gui_v2) struct Looking {
    answer: Arc<OnceLock<Looked>>,
    chosen: Option<PathBuf>,
}

impl PartialEq for Looking {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.answer, &other.answer)
    }
}

impl Eq for Looking {}

/// A session on the player's own xemu, not on a RetroArch core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::gui_v2) struct XemuStandalone {
    /// The game disc image. Only read.
    pub content: PathBuf,
    /// Every xemu installation found, usable or not.
    pub installs: Vec<XemuInstall>,
    /// The installation the session uses. With several usable ones none is
    /// chosen until the player chooses: one installation's hard disk is
    /// never used for another by EmuWiz's own choice.
    pub install: Option<usize>,
    /// Start a fresh game (a blank hard disk): none of the player's saves
    /// are read.
    pub fresh: bool,
    /// EmuWiz holds the verified blank hard disk a fresh game needs. Without
    /// it a fresh game is not offered: the start would refuse.
    pub fresh_available: bool,
    /// The installation chosen before, when it cannot be used now. Nothing
    /// takes its place until the player chooses again.
    pub gone: Option<PathBuf>,
    /// Why the look could not be made, when it could not.
    pub problem: Option<String>,
    /// The look is still running on its own thread; until it answers
    /// nothing can be started.
    pub looking: Option<Looking>,
}

/// What an installation is called on the page.
pub(super) fn install_label(kind: XemuInstallationType) -> &'static str {
    match kind {
        XemuInstallationType::Native => "xemu on this computer",
        XemuInstallationType::FlatpakUser => "xemu (Flatpak)",
        XemuInstallationType::Portable => "xemu (portable folder)",
        XemuInstallationType::Explicit => "xemu (folder you chose)",
    }
}

fn install_of(profile: &XemuProfile) -> XemuInstall {
    let why_not = if profile.eligible {
        String::new()
    } else if profile.blockers.is_empty() {
        "its settings cannot be used".to_string()
    } else {
        profile
            .blockers
            .iter()
            .map(|b| b.detail.trim_end_matches('.').to_string())
            .collect::<Vec<_>>()
            .join("; ")
    };
    XemuInstall {
        label: install_label(profile.installation_type).to_string(),
        config: profile.config_path.clone(),
        flatpak: profile.installation_type == XemuInstallationType::FlatpakUser,
        usable: profile.eligible,
        why_not,
        play: false,
    }
}

/// Said beside a copy Play does not use while another is chosen in
/// Emulator Setup.
const NOT_PLAYS_COPY: &str = "Play uses another xemu, chosen in Emulator Setup";

/// Follows the copy chosen in Emulator Setup (`play`, from
/// `xemu_chosen_copy`): that copy is marked as Play's and every other one
/// cannot be used here, so the session's settings, hard disk and EEPROM are
/// Play's. A chosen copy that cannot be started refuses with the reason.
/// With nothing chosen the list is unchanged.
fn follow_play(
    installs: &mut [XemuInstall],
    play: Option<Result<XemuProfile, String>>,
) -> Result<(), String> {
    match play {
        None => Ok(()),
        Some(Err(why)) => Err(format!(
            "Play can't use the xemu chosen in Emulator Setup: {why}. Nothing was started, and \
             EmuWiz did not switch to another xemu, because its saves would be different. Open \
             Emulator Setup to fix it or choose another copy"
        )),
        Some(Ok(copy)) => {
            for install in installs {
                if install.config == copy.config_path {
                    install.play = true;
                } else if install.usable {
                    install.usable = false;
                    NOT_PLAYS_COPY.clone_into(&mut install.why_not);
                }
            }
            Ok(())
        }
    }
}

/// The installations a discovery found, in the order it listed them.
pub(super) fn installs_from(found: &XemuProfileDiscovery) -> Vec<XemuInstall> {
    found.profiles.iter().map(install_of).collect()
}

/// The real look: reads the player's xemu settings (never changes them),
/// where Play looks for xemu, and marks the copy the start itself would use
/// for this disc: the same decision (a game's own choice, then the system's,
/// then the installation choice and the rest), not a second lookup.
fn look_at_disk(content: &std::path::Path) -> Looked {
    use archivefs_core::cheat_finder::xemu_session::player::disc_title_id;
    let inputs = crate::emulator_setup::play_copy::XemuPlayInputs::load();
    let roots = inputs.roots().ok_or_else(|| {
        "EmuWiz could not work out where xemu keeps its settings on this computer".to_string()
    })?;
    let saved = Some(
        crate::launch_readiness_page::launch_choice::LaunchChoiceState::load_default().preferences,
    );
    let title_id = disc_title_id(content).ok_or_else(|| {
        "EmuWiz could not confirm which Xbox game this file is, so it cannot tell which xemu \
         you chose for it"
            .to_string()
    })?;
    look_with(&roots, inputs.remembered.as_deref(), &saved, &title_id)
}

/// [`look_at_disk`] on given facts: the installations found, with the one the
/// start itself would use for this game marked. The start and this page ask
/// the same question (`decide_xemu`, with the game's own choice).
pub(super) fn look_with(
    roots: &archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
    remembered: Option<&str>,
    saved: &Option<Result<Vec<archivefs_core::launch::launch_choice::LaunchPreference>, String>>,
    title_id: &str,
) -> Looked {
    use archivefs_core::cheat_finder::xemu_session::player::xemu_choice_from_saved;
    let own = xemu_choice_from_saved(saved, title_id)?;
    let decision = archivefs_core::launch::decide_xemu(
        roots,
        archivefs_core::launch::XemuDecisionInputs {
            choice_profile: own.as_deref(),
            remembered,
        },
    );
    let decided = archivefs_core::launch::roots_for_decided(roots, &decision);
    let play = match decision {
        archivefs_core::launch::XemuDecision::Start { profile_id, .. } => Some(
            discover_xemu_profiles(&decided)
                .profiles
                .into_iter()
                .find(|profile| profile.profile_id == profile_id)
                .ok_or_else(|| "the xemu Play would start can't be found now".to_string()),
        ),
        archivefs_core::launch::XemuDecision::Ask(words) => Some(Err(words)),
        archivefs_core::launch::XemuDecision::CannotStart { reason, .. } => Some(Err(reason)),
    };
    let mut installs = installs_from(&discover_xemu_profiles(&decided));
    follow_play(&mut installs, play)?;
    Ok((
        installs,
        archivefs_core::xemu_blank_hdd::stored_default().is_some(),
    ))
}

impl XemuStandalone {
    /// Starts looking at the player's xemu with `look`, on its own thread.
    /// `chosen`: the installation the player chose before, kept if it is
    /// still there. `wake` is called when the answer is in.
    pub(super) fn look(
        content: PathBuf,
        chosen: Option<PathBuf>,
        look: impl FnOnce() -> Looked + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Self {
        let answer = Arc::new(OnceLock::new());
        let slot = Arc::clone(&answer);
        let started = std::thread::Builder::new()
            .name("cheat-finder-xemu-look".into())
            .spawn(move || {
                let _ = slot.set(look());
                wake();
            });
        let mut page = Self::new(content, Vec::new());
        match started {
            Ok(_) => page.looking = Some(Looking { answer, chosen }),
            // No thread: the page says so, and "Check again" asks once more.
            Err(_) => page.problem = Some("EmuWiz could not look at what is installed".into()),
        }
        page
    }

    /// The look at the real xemu ([`Self::look`]).
    pub(super) fn look_at_players(content: PathBuf, chosen: Option<PathBuf>) -> Self {
        let looked_at = content.clone();
        Self::look(content, chosen, move || look_at_disk(&looked_at), || {})
    }

    /// The same page after a new look with `look`: the player's choices
    /// stay theirs. ("Check again".)
    pub(super) fn looked_again(
        self,
        look: impl FnOnce() -> Looked + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Self {
        let chosen = self.chosen_config();
        let fresh = self.fresh;
        let mut again = Self::look(self.content, chosen, look, wake);
        again.fresh = fresh;
        again
    }

    /// [`Self::looked_again`] with the real look at the player's xemu.
    pub(super) fn look_again(self) -> Self {
        let content = self.content.clone();
        self.looked_again(move || look_at_disk(&content), || {})
    }

    pub(super) fn new(content: PathBuf, installs: Vec<XemuInstall>) -> Self {
        let mut page = Self {
            content,
            installs,
            install: None,
            fresh: false,
            fresh_available: false,
            gone: None,
            problem: None,
            looking: None,
        };
        page.install = page.only_usable();
        page
    }

    /// The one usable installation, when there is exactly one and it is not
    /// the Flatpak: Play may use a program this look cannot see, and its hard
    /// disk and saves would be other ones (owner 2026-12-22).
    fn only_usable(&self) -> Option<usize> {
        // The copy chosen in Emulator Setup is Play's, the Flatpak too.
        if let Some(play) = self.installs.iter().position(|i| i.play && i.usable) {
            return Some(play);
        }
        let mut usable = self
            .installs
            .iter()
            .enumerate()
            .filter(|(_, i)| i.usable)
            .map(|(index, _)| index);
        match (usable.next(), usable.next()) {
            (Some(only), None) if !self.installs[only].flatpak => Some(only),
            _ => None,
        }
    }

    /// Takes the look's answer once it is in. Never waits.
    pub(super) fn poll(&mut self) {
        let Some(looking) = &self.looking else {
            return;
        };
        let Some(looked) = looking.answer.get().cloned() else {
            return;
        };
        let chosen = looking.chosen.clone();
        let fresh = self.fresh;
        let content = self.content.clone();
        match looked {
            Ok((installs, fresh_available)) => {
                *self = Self::new(content, installs);
                self.fresh_available = fresh_available;
            }
            Err(why) => {
                *self = Self::new(content, Vec::new());
                self.problem = Some(why);
            }
        }
        // The player's choices stay theirs, as far as they can still be had.
        self.fresh = fresh && self.fresh_available;
        // A copy chosen in Emulator Setup is the session's: an older pick on
        // this page never stands against it.
        let play_chosen = self.installs.iter().any(|i| i.play);
        if let Some(chosen) = chosen.filter(|_| !play_chosen) {
            self.install = self
                .installs
                .iter()
                .position(|i| i.usable && i.config == chosen);
            self.gone = self.install.is_none().then_some(chosen);
        }
    }

    /// Whether any installation can run a session.
    pub(super) fn any_usable(&self) -> bool {
        self.installs.iter().any(|i| i.usable)
    }

    /// The installation the player has chosen, by its settings file.
    pub(super) fn chosen_config(&self) -> Option<PathBuf> {
        self.install
            .and_then(|i| self.installs.get(i))
            .map(|i| i.config.clone())
            .or_else(|| self.looking.as_ref().and_then(|l| l.chosen.clone()))
            .or_else(|| self.gone.clone())
    }

    /// The player's choice of installation, when it can be used.
    pub(super) fn choose(&mut self, index: usize) {
        if self.installs.get(index).is_some_and(|i| i.usable) {
            self.install = Some(index);
            self.gone = None;
        }
    }

    /// Whether the start may go ahead: a usable installation is chosen.
    pub(super) fn may_start(&self) -> bool {
        self.looking.is_none() && self.install.is_some()
    }

    /// The start the player chose, for xemu's own start.
    pub(super) fn start(&self, test_display: bool) -> XemuStart {
        XemuStart {
            fresh: self.fresh && self.fresh_available,
            blind: false,
            test_display,
            config: self.chosen_config(),
            program_setting: None,
            managed: Vec::new(),
            remembered: None,
            saved_choices: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::patch_manager::XemuProfileScope;

    fn install(name: &str, usable: bool) -> XemuInstall {
        XemuInstall {
            play: false,
            label: format!("xemu {name}"),
            config: PathBuf::from(format!("/home/p/{name}/xemu.toml")),
            flatpak: false,
            usable,
            why_not: if usable {
                String::new()
            } else {
                "no settings".into()
            },
        }
    }

    fn waited(page: &mut XemuStandalone) {
        for _ in 0..200 {
            page.poll();
            if page.looking.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the look never answered");
    }

    /// With a copy chosen in Emulator Setup the page uses exactly Play's
    /// copy, even the Flatpak and even over an older pick on this page; the
    /// other copies are listed but cannot be used. A chosen copy that can't
    /// start refuses with the reason; with no choice nothing changes.
    #[test]
    fn the_page_uses_the_copy_play_starts() {
        let profile = |name: &str, kind| XemuProfile {
            profile_id: format!("xemu:/home/p/{name}"),
            installation_type: kind,
            scope: XemuProfileScope::User,
            configuration_path: PathBuf::from(format!("/home/p/{name}")),
            config_path: PathBuf::from(format!("/home/p/{name}/xemu.toml")),
            provenance: "test",
            eligible: true,
            blockers: Vec::new(),
            executable_candidates: Vec::new(),
            once: None,
        };
        let mut flatpak = install("flat", true);
        flatpak.flatpak = true;
        let all = || vec![install("own", true), flatpak.clone()];

        let mut installs = all();
        follow_play(
            &mut installs,
            Some(Ok(profile("flat", XemuInstallationType::FlatpakUser))),
        )
        .unwrap();
        assert!(installs[1].play && installs[1].usable);
        assert!(!installs[0].usable && installs[0].why_not == NOT_PLAYS_COPY);
        // Chosen by itself, though it is the Flatpak, over the page's own
        // earlier pick of the other copy.
        let looked = installs.clone();
        let mut page = XemuStandalone::look(
            "/g/a.iso".into(),
            Some("/home/p/own/xemu.toml".into()),
            move || Ok((looked, true)),
            || {},
        );
        waited(&mut page);
        assert_eq!(page.install, Some(1));
        assert!(page.gone.is_none() && page.may_start());
        assert_eq!(
            page.start(false).config,
            Some(PathBuf::from("/home/p/flat/xemu.toml"))
        );

        let mut installs = all();
        let why = follow_play(
            &mut installs,
            Some(Err("the xemu you chose can't be found".into())),
        )
        .unwrap_err();
        assert!(
            why.contains("can't be found") && why.contains("Emulator Setup"),
            "{why}"
        );

        let mut installs = all();
        follow_play(&mut installs, None).unwrap();
        assert_eq!(installs, all());
    }

    #[test]
    fn one_usable_installation_is_chosen_by_itself() {
        let page = XemuStandalone::new(
            "/g/a.iso".into(),
            vec![install("a", false), install("b", true)],
        );
        assert_eq!(page.install, Some(1));
        assert!(page.may_start());
    }

    #[test]
    fn the_flatpak_waits_for_the_player_even_when_it_is_the_only_one() {
        let mut flatpak = install("a", true);
        flatpak.flatpak = true;
        for others in [vec![], vec![install("own", false)]] {
            let installs = [vec![flatpak.clone()], others].concat();
            let mut page = XemuStandalone::new("/g/a.iso".into(), installs);
            assert_eq!(page.install, None);
            assert!(!page.may_start());
            page.choose(0);
            assert!(page.may_start());
        }
        // The choice they made before is gone: the Flatpak does not step in.
        let mut page = XemuStandalone::look(
            "/g/a.iso".into(),
            Some("/home/p/own/xemu.toml".into()),
            move || Ok((vec![flatpak], true)),
            || {},
        );
        waited(&mut page);
        assert!(page.gone.is_some() && !page.may_start());
        // Nor does another of their own: its saves are different ones.
        let mut page = XemuStandalone::look(
            "/g/a.iso".into(),
            Some("/home/p/own/xemu.toml".into()),
            || Ok((vec![install("other", true)], true)),
            || {},
        );
        waited(&mut page);
        // Looking again does not forget what they had chosen.
        let mut page = page.looked_again(|| Ok((vec![install("other", true)], true)), || {});
        waited(&mut page);
        assert!(page.gone.is_some() && !page.may_start());
        page.choose(0);
        assert!(page.gone.is_none() && page.may_start());
    }

    #[test]
    fn several_usable_installations_wait_for_the_player() {
        let mut page = XemuStandalone::new(
            "/g/a.iso".into(),
            vec![install("a", true), install("b", true)],
        );
        assert_eq!(page.install, None);
        assert!(!page.may_start());
        page.choose(1);
        assert_eq!(page.install, Some(1));
        assert_eq!(
            page.start(false).config,
            Some(PathBuf::from("/home/p/b/xemu.toml"))
        );
    }

    #[test]
    fn an_unusable_installation_cannot_be_chosen() {
        let mut page = XemuStandalone::new(
            "/g/a.iso".into(),
            vec![install("a", false), install("b", true), install("c", true)],
        );
        page.choose(0);
        assert_eq!(page.install, None, "an unusable one is refused");
        assert!(page.any_usable(), "the other two can still be chosen");
        let none = XemuStandalone::new("/g/a.iso".into(), vec![install("a", false)]);
        assert!(!none.any_usable());
        assert!(!none.may_start());
    }

    #[test]
    fn the_start_carries_the_players_choices() {
        let mut page = XemuStandalone::new("/g/a.iso".into(), vec![install("a", true)]);
        let saves = page.start(false);
        assert!(!saves.fresh && !saves.blind && !saves.test_display);
        page.fresh = true;
        // Without EmuWiz's blank hard disk a fresh game cannot be started.
        assert!(!page.start(true).fresh);
        page.fresh_available = true;
        let fresh = page.start(true);
        assert!(fresh.fresh && fresh.test_display);
        assert_eq!(fresh.config, Some(PathBuf::from("/home/p/a/xemu.toml")));
    }

    #[test]
    fn the_look_answers_on_its_own_thread_and_keeps_the_players_choices() {
        let chosen = PathBuf::from("/home/p/b/xemu.toml");
        let mut page = XemuStandalone::look(
            "/g/a.iso".into(),
            Some(chosen.clone()),
            || Ok((vec![install("a", true), install("b", true)], true)),
            || {},
        );
        page.fresh = true;
        // Until it answers nothing can start, and the earlier choice is not lost.
        assert!(!page.may_start());
        assert_eq!(page.chosen_config(), Some(chosen));
        waited(&mut page);
        assert!(page.fresh, "a fresh game stays chosen");
        assert_eq!(page.install, Some(1), "the earlier installation is kept");
        assert!(page.may_start());
    }

    #[test]
    fn check_again_looks_again_and_keeps_the_players_choices() {
        let mut page = XemuStandalone::new(
            "/g/a.iso".into(),
            vec![install("a", true), install("b", true)],
        );
        page.fresh_available = true;
        page.choose(1);
        page.fresh = true;
        let mut again = page.looked_again(
            || Ok((vec![install("a", true), install("b", true)], true)),
            || {},
        );
        assert!(again.looking.is_some(), "a new look is running");
        assert!(again.fresh);
        assert_eq!(
            again.chosen_config(),
            Some(PathBuf::from("/home/p/b/xemu.toml"))
        );
        assert!(!again.may_start(), "nothing starts until it has answered");
        waited(&mut again);
        assert_eq!(again.install, Some(1));
        assert!(again.fresh && again.may_start());
    }

    #[test]
    fn a_failed_look_says_why_and_starts_nothing() {
        let mut page = XemuStandalone::look(
            "/g/a.iso".into(),
            None,
            || Err("EmuWiz could not work out where xemu keeps its settings".into()),
            || {},
        );
        waited(&mut page);
        assert!(
            page.problem
                .as_deref()
                .is_some_and(|p| p.contains("settings"))
        );
        assert!(!page.any_usable());
        assert!(!page.may_start());
    }

    #[test]
    fn a_choice_that_is_gone_after_the_look_is_not_kept() {
        let mut page = XemuStandalone::look(
            "/g/a.iso".into(),
            Some(PathBuf::from("/home/p/gone/xemu.toml")),
            || Ok((vec![install("a", true), install("b", true)], true)),
            || {},
        );
        waited(&mut page);
        assert_eq!(
            page.install, None,
            "two usable ones and the old choice is gone"
        );
    }

    #[test]
    fn a_discovery_becomes_installations_with_their_reasons() {
        let usable = XemuProfile {
            profile_id: "p1".into(),
            installation_type: XemuInstallationType::FlatpakUser,
            scope: XemuProfileScope::User,
            configuration_path: "/home/p/.var/app/app.xemu.xemu".into(),
            config_path: "/home/p/.var/app/app.xemu.xemu/xemu.toml".into(),
            provenance: "test",
            eligible: true,
            blockers: Vec::new(),
            executable_candidates: Vec::new(),
            once: None,
        };
        let mut broken = usable.clone();
        broken.profile_id = "p2".into();
        broken.installation_type = XemuInstallationType::Native;
        broken.eligible = false;
        let found = XemuProfileDiscovery {
            profiles: vec![usable, broken],
            warnings: Vec::new(),
            complete: true,
        };
        let installs = installs_from(&found);
        assert_eq!(installs.len(), 2);
        assert_eq!(installs[0].label, "xemu (Flatpak)");
        assert!(installs[0].usable && installs[0].why_not.is_empty());
        assert_eq!(installs[1].label, "xemu on this computer");
        assert!(!installs[1].usable);
        assert_eq!(installs[1].why_not, "its settings cannot be used");
    }
}

#[cfg(test)]
mod page_follows_the_decision_tests {
    use super::*;
    use archivefs_core::launch::launch_choice::LaunchPreference;
    use std::os::unix::fs::PermissionsExt;

    fn stand_in(path: &std::path::Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Installation xemu-kvm, "Default for Xbox" the Flatpak: the page marks
    /// the Flatpak (what the start decides), a game's own choice native
    /// marks xemu-kvm, and choices that cannot be read or are not loaded are
    /// errors, never "nothing chosen".
    #[test]
    fn the_page_marks_what_the_start_decides() {
        use archivefs_core::emulator_install_choice::{Choice, set_in_memory_for_test};
        let _lock = crate::emulator_setup::xemu_test_lock();
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let native = home.join(".local/share/xemu/xemu");
        let flatpak = home.join(".var/app/app.xemu.xemu/data/xemu/xemu");
        for folder in [&native, &flatpak] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("xemu.toml"), b"[sys]\n").unwrap();
        }
        std::fs::create_dir_all(home.join(".local/share/flatpak/app/app.xemu.xemu")).unwrap();
        let kvm = home.join("Applications/xemu-kvm");
        stand_in(&kvm);
        let launcher = home.join("bin/flatpak");
        stand_in(&launcher);
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(Some(launcher));
        set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm.clone() }));
        let roots = archivefs_core::patch_manager::XemuProfileDiscoveryRoots {
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            home: home.clone(),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: vec![kvm.clone()],
            candidate_executables: Vec::new(),
            once: None,
            known_version_outputs: Default::default(),
            appimage_directory: None,
            path_override: Some(Vec::new()),
        };
        let flatpak_id = format!("xemu:{}", flatpak.display());
        let native_id = format!("xemu:{}", native.display());
        let played = |saved: &Option<Result<Vec<LaunchPreference>, String>>| {
            look_with(&roots, None, saved, "4D530002").map(|(installs, _)| {
                installs
                    .iter()
                    .find(|install| install.play)
                    .map(|install| install.flatpak)
            })
        };
        let system_flatpak =
            LaunchPreference::system("Xbox", &format!("standalone/xemu/{flatpak_id}"));
        let own_native =
            LaunchPreference::game("Xbox", "4D530002", &format!("standalone/xemu/{native_id}"));
        assert_eq!(
            played(&Some(Ok(vec![system_flatpak.clone()]))),
            Ok(Some(true)),
            "the system's Flatpak, though Emulator Setup says xemu-kvm"
        );
        assert_eq!(
            played(&Some(Ok(vec![system_flatpak, own_native]))),
            Ok(Some(false)),
            "the game's own choice above the system's"
        );
        assert!(played(&Some(Err("bad".into()))).is_err(), "unreadable");
        assert!(played(&None).is_err(), "not loaded");
        // X2: the program chosen in Emulator Setup is gone: no other program
        // takes its place on the native settings.
        let gone = home.join("Applications/xemu-gone");
        set_in_memory_for_test("xemu", Some(Choice::Path { path: gone.clone() }));
        let mut chosen_gone = roots.clone();
        chosen_gone.explicit_executables = vec![gone];
        stand_in(&home.join(".local/bin/xemu"));
        let natives = Some(Ok(vec![LaunchPreference::system(
            "Xbox",
            &format!("standalone/xemu/{native_id}"),
        )]));
        assert!(
            look_with(&chosen_gone, None, &natives, "4D530002").is_err(),
            "the page asks the question the start asks"
        );
        set_in_memory_for_test("xemu", None);
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(None);
    }
}
