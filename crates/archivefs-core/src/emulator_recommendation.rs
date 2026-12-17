//! Which emulator or core suits one game for one purpose, from facts.
//!
//! Callers (Library, game pages, Museum Explore, Cheats, Save Centre, Home,
//! Mr Wizzy) ask [`recommend`] and show its answer; nobody guesses from file
//! names or the platform alone. The player's own choice stays the default for
//! ordinary play: an alternative is recommended only when the requested
//! feature or the game's format needs one, and it never changes the global
//! preference. Compatibility that is not known is reported as unknown.

/// What the player wants to do with the game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Feature {
    Play,
    /// A verified Museum discovery (its id) that must reproduce exactly.
    Explore(String),
    /// Cheat codes or Cheat Finder; the cheat id when one is chosen.
    Cheats(Option<String>),
    Mods,
    SaveStates,
    Widescreen,
    Resolution,
    FrameRate,
    TexturePack,
}

/// What EmuWiz knows about the game, gathered by the caller from existing
/// evidence (the catalogue, the member inside an archive, the file header).
#[derive(Clone, Debug, Default)]
pub struct GameIdentity {
    pub platform: String,
    /// Extension of the file the emulator would read (the member, not the zip).
    pub extension: String,
    pub in_archive: bool,
    /// NES: the dump has no iNES header.
    pub headerless: bool,
    /// Game Boy cartridge-type byte (0x147), when read.
    pub gb_cartridge_type: Option<u8>,
    /// The emulator and core a Museum discovery was verified on, if any.
    pub verified_on: Option<VerifiedOn>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedOn {
    pub emulator: String,
    pub core: Option<String>,
}

/// One emulator or core, with its real identity (symlinks resolved).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub emulator: String,
    pub core: Option<String>,
    /// The Update Centre row key (the installation's executable path).
    pub install_id: Option<String>,
    pub installed: bool,
    pub needs_update: bool,
}

impl Choice {
    fn name(&self) -> &str {
        self.core.as_deref().unwrap_or(&self.emulator)
    }
    fn same(&self, other: &Choice) -> bool {
        self.emulator == other.emulator && self.core == other.core
    }
}

/// How the emulator treats a feature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    Yes,
    No,
    Unknown,
}

/// What an option does; the UI words each one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    PlayWithPreferred,
    PlayWithRecommended,
    ExploreWith(Choice),
    Install(Choice),
    UpdateCore(Choice),
    FixCompatibility(String),
    Why,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recommendation {
    /// The player's own choice, whenever one is set.
    pub preferred: Option<Choice>,
    /// May equal `preferred`.
    pub recommended: Choice,
    /// True when the feature needs something other than the preference.
    pub differs: bool,
    /// One plain-English sentence.
    pub why: String,
    /// Label and value pairs for "Technical details".
    pub technical: Vec<(String, String)>,
    /// Ordered; only the actions that apply.
    pub actions: Vec<Action>,
    /// Plain words about existing saves; filled by the Save Centre line.
    pub save_note: Option<String>,
}

/// Facts about specific cores. `None` means nothing is known.
fn rejects(core: &str, game: &GameIdentity) -> Option<&'static str> {
    match core {
        "fceumm" if game.platform == "NES" && game.headerless => {
            Some("FCEUmm rejects NES dumps without a header; Mesen accepts them.")
        }
        "gambatte" if game.gb_cartridge_type == Some(0xFC) => {
            Some("Gambatte refuses the Game Boy Camera cartridge; mGBA loads it.")
        }
        _ => None,
    }
}

/// Cores that accepted cheat codes (raw RAM and Game Genie / GameShark) in
/// BigBrain's headless tests on 2026-12-17 (core-matrix.json, schema 1). It
/// means the code was accepted and changed the screen, not that an intended
/// hidden screen appeared. `nestopia` is left out: on this machine that name is
/// a symlink to the Mesen core, so it is Mesen's result. `quicknes` and
/// `fixnes` showed no reliable effect, which is unknown, not unsupported.
const CHEATS_ACCEPTED: &[&str] = &[
    "snes9x",
    "snes9x2010",
    "snes9x2005",
    "bsnes",
    "bsnes_mercury_balanced",
    "bsnes2014_balanced",
    "mesen-s",
    "mednafen_snes",
    "mesen",
    "fceumm",
    "gambatte",
    "mgba",
    "gearboy",
    "tgbdual",
    "vbam",
    "genesis_plus_gx",
    "picodrive",
    "smsplus",
    "gearsystem",
];

/// System-folder core names that are really a different core there, from
/// BigBrain's out-of-process probe of every core (2026-12-17). The Flatpak
/// build of the same name is the genuine core. Names alone must never be
/// trusted: `fceumm_libretro.so` in the system folder is Mesen.
pub const SYSTEM_CORE_REALLY_IS: &[(&str, &str)] = &[
    ("fceumm", "Mesen"),
    ("nestopia", "Mesen"),
    ("mupen64plus_next", "ParaLLEl N64"),
    ("pcsx_rearmed", "Mednafen PSX"),
    ("melondsds", "DeSmuME"),
    ("mame", "MAME 2003-Plus"),
    ("stella", "Stella 2023"),
    ("mednafen_psx_hw", "Mednafen PSX"),
    ("bluemsx", "fMSX"),
];

/// What a system-folder core of this name really is, if it is a stand-in.
#[must_use]
pub fn system_core_really_is(core: &str) -> Option<&'static str> {
    SYSTEM_CORE_REALLY_IS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(core))
        .map(|(_, real)| *real)
}

/// Features a core is known to support; everything else is `Unknown`.
/// The genuine (Flatpak) Nestopia changes the screen for Game Genie codes but
/// ignored a raw RAM code that Mesen and FCEUmm accept, so it stays `Unknown`
/// for cheats rather than being claimed.
#[must_use]
pub fn supports(core: &str, feature: &Feature) -> Support {
    match feature {
        Feature::Play => Support::Yes,
        Feature::Cheats(_) if CHEATS_ACCEPTED.contains(&core.to_ascii_lowercase().as_str()) => {
            Support::Yes
        }
        _ => Support::Unknown,
    }
}

/// The recommendation for `game` and `feature`, given what is on the machine
/// and the player's preference. Synchronous and cheap: no disk access.
/// `None` when no candidate can do the job.
#[must_use]
pub fn recommend(
    game: &GameIdentity,
    feature: &Feature,
    candidates: &[Choice],
    preferred: Option<&Choice>,
) -> Option<Recommendation> {
    let needed = game
        .verified_on
        .as_ref()
        .filter(|_| matches!(feature, Feature::Explore(_)));
    let works = |c: &Choice| {
        rejects(c.name(), game).is_none()
            && needed.is_none_or(|v| v.emulator.eq_ignore_ascii_case(&c.emulator))
            && supports(c.name(), feature) != Support::No
    };
    let preferred = preferred.and_then(|p| candidates.iter().find(|c| c.same(p)));
    let why_not = preferred
        .and_then(|p| rejects(p.name(), game))
        .map(str::to_string);
    let recommended = match preferred.filter(|p| p.installed && works(p)) {
        Some(p) => p,
        None => candidates
            .iter()
            .filter(|c| works(c))
            .max_by_key(|c| (c.installed, !c.needs_update))?,
    };
    let differs = preferred.is_some_and(|p| !p.same(recommended));
    let mut actions = Vec::new();
    if preferred.is_some() {
        actions.push(Action::PlayWithPreferred);
    }
    if differs || preferred.is_none() {
        actions.push(Action::PlayWithRecommended);
    }
    if needed.is_some() {
        actions.push(Action::ExploreWith(recommended.clone()));
    }
    if !recommended.installed {
        actions.push(Action::Install(recommended.clone()));
    } else if recommended.needs_update {
        actions.push(Action::UpdateCore(recommended.clone()));
    }
    if let Some(reason) = &why_not {
        actions.push(Action::FixCompatibility(reason.clone()));
    }
    actions.push(Action::Why);
    let why = match (&why_not, needed) {
        (Some(reason), _) => reason.clone(),
        (None, Some(v)) => format!("This discovery was verified on {}.", v.emulator),
        (None, None) if differs => format!("{} suits this better.", recommended.name()),
        (None, None) => "Your preferred emulator can do this.".to_string(),
    };
    let mut technical = vec![("Emulator".to_string(), recommended.emulator.clone())];
    if let Some(core) = &recommended.core {
        technical.push(("Core".to_string(), core.clone()));
    }
    Some(Recommendation {
        preferred: preferred.cloned(),
        recommended: recommended.clone(),
        differs,
        why,
        technical,
        actions,
        save_note: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(emulator: &str, core: Option<&str>, installed: bool) -> Choice {
        Choice {
            emulator: emulator.into(),
            core: core.map(str::to_string),
            install_id: None,
            installed,
            needs_update: false,
        }
    }

    fn nes(headerless: bool) -> GameIdentity {
        GameIdentity {
            platform: "NES".into(),
            extension: "nes".into(),
            headerless,
            ..GameIdentity::default()
        }
    }

    #[test]
    fn the_preferred_emulator_stays_the_answer_when_it_can_do_the_job() {
        let fceumm = cand("RetroArch", Some("fceumm"), true);
        let all = [fceumm.clone(), cand("Mesen", Some("mesen"), true)];
        let r = recommend(&nes(false), &Feature::Play, &all, Some(&fceumm)).unwrap();
        assert_eq!(r.recommended.core.as_deref(), Some("fceumm"));
        assert!(!r.differs);
    }

    #[test]
    fn a_headerless_nes_dump_moves_to_mesen_without_changing_the_preference() {
        let fceumm = cand("RetroArch", Some("fceumm"), true);
        let mesen = cand("Mesen", Some("mesen"), false);
        let all = [fceumm.clone(), mesen.clone()];
        let r = recommend(&nes(true), &Feature::Play, &all, Some(&fceumm)).unwrap();
        assert_eq!(r.recommended.emulator, "Mesen");
        assert!(r.differs);
        assert_eq!(
            r.preferred.as_ref().unwrap().core.as_deref(),
            Some("fceumm")
        );
        assert!(r.why.contains("without a header"));
        assert!(r.actions.contains(&Action::Install(mesen)));
        assert!(r.actions.contains(&Action::PlayWithPreferred));
        assert!(
            r.actions
                .iter()
                .any(|a| matches!(a, Action::FixCompatibility(_)))
        );
    }

    #[test]
    fn a_discovery_is_never_offered_on_an_emulator_it_was_not_verified_on() {
        let mut game = nes(false);
        game.verified_on = Some(VerifiedOn {
            emulator: "Mesen".into(),
            core: None,
        });
        let all = [
            cand("RetroArch", Some("fceumm"), true),
            cand("Mesen", None, true),
        ];
        let r = recommend(&game, &Feature::Explore("magic-candle".into()), &all, None).unwrap();
        assert_eq!(r.recommended.emulator, "Mesen");
        assert!(
            r.actions
                .iter()
                .any(|a| matches!(a, Action::ExploreWith(c) if c.emulator == "Mesen"))
        );
    }

    #[test]
    fn the_game_boy_camera_avoids_gambatte() {
        let game = GameIdentity {
            platform: "Game Boy".into(),
            extension: "gb".into(),
            gb_cartridge_type: Some(0xFC),
            ..GameIdentity::default()
        };
        let all = [
            cand("RetroArch", Some("gambatte"), true),
            cand("RetroArch", Some("mgba"), true),
        ];
        let r = recommend(&game, &Feature::Play, &all, None).unwrap();
        assert_eq!(r.recommended.core.as_deref(), Some("mgba"));
    }

    #[test]
    fn unknown_support_is_reported_as_unknown() {
        assert_eq!(supports("fceumm", &Feature::Widescreen), Support::Unknown);
        assert_eq!(
            supports("quicknes", &Feature::Cheats(None)),
            Support::Unknown
        );
        assert_eq!(supports("gambatte", &Feature::Cheats(None)), Support::Yes);
        assert_eq!(
            supports("nestopia", &Feature::Cheats(None)),
            Support::Unknown
        );
        assert_eq!(system_core_really_is("fceumm"), Some("Mesen"));
        assert_eq!(system_core_really_is("gambatte"), None);
    }
}
