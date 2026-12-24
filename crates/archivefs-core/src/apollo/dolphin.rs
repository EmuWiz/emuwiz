//! APOLLO picture styles for Dolphin (GameCube, Wii).
//!
//! A style is turned into Dolphin's own per-start options: `-C
//! Graphics.Settings.InternalResolution=2`. Dolphin keeps such a value for that
//! run only (its command-line layer is never saved), so nothing is written:
//! not `Dolphin.ini`, not `GFX.ini`, not a game's own file, and there is
//! nothing to back up or undo for the start itself. Undo only changes EmuWiz's
//! own remembered choice.
//!
//! What the source of Dolphin 2503 says (read, not run) and this module relies
//! on:
//! * `-C <System>.<Section>.<Key>=<Value>` exists and is repeatable.
//! * The command-line layer ranks below a game's own file
//!   (`GameSettings/<ID>.ini`): a value the player set for one game wins over
//!   the style by Dolphin's own rule. [`shadowed_by_game_file`] finds those so
//!   the page can say so.
//! * `Graphics.Settings.InternalResolution` is a whole number (1 = native,
//!   2 = 2x, ...), `Graphics.Settings.MSAA` the sample count (1 = off; a count
//!   the graphics backend lacks falls back to 1).
//! * A game's file names the same settings `[Video_Settings]` /
//!   `InternalResolution` and `MSAA` (or `[Graphics.Settings]`).
//!
//! A version older than the one read, or one that cannot be read, gets no
//! styles and Dolphin starts as it always did. Only these two settings are
//! used: the names and values of the others (texture filtering, anisotropy,
//! post-processing) have not been read for this version.

use std::ffi::OsString;
use std::path::Path;

use super::presets::VisualPreset;
use super::store::{
    DisplayChoiceSource, default_display_presets_path, effective_display_choice,
    load_display_presets_at,
};

/// The emulator id used for Dolphin choices, matching the launch adapter id.
pub const DOLPHIN_EMULATOR_ID: &str = "dolphin";

/// The oldest Dolphin version (year and month, as in `2503`) whose source was
/// read for these options.
pub const MIN_VERSION: u32 = 2503;

/// One setting a style sets for a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StyleSetting {
    /// The words the page uses.
    pub label: &'static str,
    /// The `-C` name.
    pub name: &'static str,
    /// The key in a game's own file.
    pub game_key: &'static str,
    pub value: u32,
}

const INTERNAL_RESOLUTION: (&str, &str, &str) = (
    "internal resolution",
    "Graphics.Settings.InternalResolution",
    "InternalResolution",
);
const MSAA: (&str, &str, &str) = ("anti-aliasing", "Graphics.Settings.MSAA", "MSAA");

const fn setting(kind: (&'static str, &'static str, &'static str), value: u32) -> StyleSetting {
    StyleSetting {
        label: kind.0,
        name: kind.1,
        game_key: kind.2,
        value,
    }
}

/// What this Dolphin can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DolphinDisplayCapabilities {
    /// The version as `YYMM` (`2509-1` is 2509), or `None` when unknown.
    pub version: Option<u32>,
}

impl DolphinDisplayCapabilities {
    /// From the text Dolphin gives for its version (for example
    /// `Dolphin 2509-1`, or `2503`). Anything else (the old `5.0-21088`
    /// numbering, a different program's output) is unknown.
    #[must_use]
    pub fn from_version_text(text: Option<&str>) -> Self {
        Self {
            version: text.and_then(parse_version),
        }
    }

    fn usable(&self) -> bool {
        self.version.is_some_and(|v| v >= MIN_VERSION)
    }

    /// Whether `preset` is offered here.
    #[must_use]
    pub fn supports(&self, preset: VisualPreset) -> bool {
        self.usable() && settings_for(preset).is_some()
    }

    /// The styles offered, in the usual order.
    #[must_use]
    pub fn offered(&self) -> Vec<VisualPreset> {
        VisualPreset::ALL
            .into_iter()
            .filter(|p| self.supports(*p))
            .collect()
    }
}

fn parse_version(text: &str) -> Option<u32> {
    let t = text.trim();
    let t = t
        .strip_prefix("Dolphin")
        .or_else(|| t.strip_prefix("dolphin"))
        .map_or(t, str::trim_start);
    let (number, rest) = match t.split_once('-') {
        Some((number, rest)) => (number, Some(rest)),
        None => (t, None),
    };
    if number.len() != 4 || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // `2509-1` (a revision) is fine; `5.0-21088` is not four digits above.
    if rest.is_some_and(|r| r.is_empty() || !r.bytes().all(|b| b.is_ascii_alphanumeric())) {
        return None;
    }
    let value: u32 = number.parse().ok()?;
    // Year and month: 25xx, 26xx; month 01..12.
    ((2000..=9999).contains(&value) && (1..=12).contains(&(value % 100))).then_some(value)
}

/// What each style sets. `None`: the style cannot be shown by these options
/// (the screen-shader styles).
#[must_use]
pub fn settings_for(preset: VisualPreset) -> Option<Vec<StyleSetting>> {
    let (resolution, samples) = match preset {
        VisualPreset::Original => (1, 1),
        VisualPreset::Balanced => (2, 1),
        VisualPreset::SmoothHd => (3, 4),
        VisualPreset::CartoonHd | VisualPreset::ClassicCrt | VisualPreset::ModernRetro => {
            return None;
        }
    };
    Some(vec![
        setting(INTERNAL_RESOLUTION, resolution),
        setting(MSAA, samples),
    ])
}

/// The `-C` options for `preset`, or `None` when it is not offered here.
#[must_use]
pub fn style_arguments(
    preset: VisualPreset,
    caps: &DolphinDisplayCapabilities,
) -> Option<Vec<OsString>> {
    if !caps.usable() {
        return None;
    }
    let settings = settings_for(preset)?;
    let mut arguments = Vec::new();
    for s in settings {
        arguments.push(OsString::from("-C"));
        arguments.push(OsString::from(format!("{}={}", s.name, s.value)));
    }
    Some(arguments)
}

/// The settings of `preset` that the player's own file for this game
/// (`GameSettings/<ID>.ini`) already sets, as the words the page uses: the
/// game's own value wins over the style for those. Reads section and key names
/// only; no value is kept.
#[must_use]
pub fn shadowed_by_game_file(preset: VisualPreset, game_ini: &str) -> Vec<&'static str> {
    let Some(settings) = settings_for(preset) else {
        return Vec::new();
    };
    let mut inside = false;
    let mut set: Vec<String> = Vec::new();
    for line in game_ini.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix('[') {
            inside = rest.split_once(']').is_some_and(|(name, _)| {
                let name = name.trim();
                name.eq_ignore_ascii_case("Video_Settings")
                    || name.eq_ignore_ascii_case("Graphics.Settings")
            });
        } else if inside
            && !t.starts_with('#')
            && !t.starts_with(';')
            && let Some((key, _)) = t.split_once('=')
        {
            set.push(key.trim().to_ascii_lowercase());
        }
    }
    settings
        .into_iter()
        .filter(|s| set.iter().any(|k| *k == s.game_key.to_ascii_lowercase()))
        .map(|s| s.label)
        .collect()
}

/// The plain-English line for the page when the game's own file sets some of
/// what the style would, or `None`.
#[must_use]
pub fn game_file_note(shadowed: &[&str]) -> Option<String> {
    if shadowed.is_empty() {
        return None;
    }
    Some(format!(
        "Your own settings for this game in Dolphin already set the {}, so they are used instead of the style for that. The rest of the style applies.",
        shadowed.join(" and the ")
    ))
}

/// What was added to a launch, for the log and the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedDolphinStyle {
    pub preset: VisualPreset,
    pub source: DisplayChoiceSource,
    /// Settings of the style the player's own game file overrides.
    pub shadowed: Vec<&'static str>,
}

/// Adds the remembered style for this game (else for its system) to
/// `arguments`. Never blocks Play: anything unreadable or unsupported is
/// logged and the arguments are left as they are.
/// `version_text` is what the installation reported; `game_ini` is the text of
/// the player's own `GameSettings/<ID>.ini` when it exists (only key names are
/// looked at).
pub fn apply_remembered_dolphin_style(
    store: &Path,
    platform_id: &str,
    game_key: &str,
    version_text: Option<&str>,
    game_ini: Option<&str>,
    arguments: &mut Vec<OsString>,
) -> Option<AppliedDolphinStyle> {
    if !store.exists() {
        return None;
    }
    let file = match load_display_presets_at(store) {
        Ok(file) => file,
        Err(error) => {
            log::warn!("APOLLO: Dolphin picture style not applied: {error}");
            return None;
        }
    };
    let (choice, source) =
        effective_display_choice(&file, DOLPHIN_EMULATOR_ID, platform_id, Some(game_key))?;
    let preset = choice.preset?;
    let caps = DolphinDisplayCapabilities::from_version_text(version_text);
    let Some(extra) = style_arguments(preset, &caps) else {
        log::warn!("APOLLO: Dolphin picture style not applied: not offered for this Dolphin");
        return None;
    };
    arguments.extend(extra);
    let shadowed = game_ini
        .map(|ini| shadowed_by_game_file(preset, ini))
        .unwrap_or_default();
    Some(AppliedDolphinStyle {
        preset,
        source,
        shadowed,
    })
}

/// [`apply_remembered_dolphin_style`] against EmuWiz's own saved choices.
pub fn apply_saved_dolphin_style(
    platform_id: &str,
    game_key: &str,
    version_text: Option<&str>,
    game_ini: Option<&str>,
    arguments: &mut Vec<OsString>,
) -> Option<AppliedDolphinStyle> {
    let store = default_display_presets_path().ok()?;
    apply_remembered_dolphin_style(
        &store,
        platform_id,
        game_key,
        version_text,
        game_ini,
        arguments,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(text: &str) -> DolphinDisplayCapabilities {
        DolphinDisplayCapabilities::from_version_text(Some(text))
    }

    #[test]
    fn only_a_version_whose_source_was_read_gets_styles() {
        for ok in ["Dolphin 2509-1", "2503", "dolphin 2603", " Dolphin 2503 "] {
            assert!(caps(ok).supports(VisualPreset::Balanced), "{ok}");
        }
        for bad in [
            "Dolphin 2412",
            "Dolphin 5.0-21088",
            "5.0",
            "dolphin 23.08.5",
            "Dolphin 2513",
            "Dolphin 2500",
            "Dolphin 2503-",
            "Dolphin 2503-1 2",
            "",
        ] {
            assert!(!caps(bad).supports(VisualPreset::Balanced), "{bad}");
        }
        assert!(
            !DolphinDisplayCapabilities::from_version_text(None).supports(VisualPreset::Original)
        );
    }

    #[test]
    fn the_arguments_are_dolphins_own_per_start_options() {
        let c = caps("Dolphin 2509-1");
        let args = |p| {
            style_arguments(p, &c)
                .unwrap()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            args(VisualPreset::Original),
            [
                "-C",
                "Graphics.Settings.InternalResolution=1",
                "-C",
                "Graphics.Settings.MSAA=1"
            ]
        );
        assert_eq!(
            args(VisualPreset::Balanced)[1],
            "Graphics.Settings.InternalResolution=2"
        );
        assert_eq!(args(VisualPreset::SmoothHd)[3], "Graphics.Settings.MSAA=4");
    }

    #[test]
    fn the_screen_shader_styles_are_not_offered_and_unknown_versions_get_nothing() {
        let c = caps("Dolphin 2509-1");
        assert_eq!(
            c.offered(),
            [
                VisualPreset::Original,
                VisualPreset::Balanced,
                VisualPreset::SmoothHd
            ]
        );
        for p in [
            VisualPreset::CartoonHd,
            VisualPreset::ClassicCrt,
            VisualPreset::ModernRetro,
        ] {
            assert!(style_arguments(p, &c).is_none());
        }
        let unknown = DolphinDisplayCapabilities::from_version_text(Some("Dolphin 5.0-21088"));
        assert!(unknown.offered().is_empty());
        assert!(style_arguments(VisualPreset::Original, &unknown).is_none());
    }

    #[test]
    fn the_players_own_game_file_is_found_by_key_name_only() {
        let ini = "[Core]\nCPUCore = 1\n[Video_Settings]\n# comment\nInternalResolution = 4\n[Video_Hacks]\nMSAA = 9\n";
        assert_eq!(
            shadowed_by_game_file(VisualPreset::Balanced, ini),
            ["internal resolution"]
        );
        let both = "[Graphics.Settings]\nmsaa=2\nInternalResolution=1\n";
        assert_eq!(
            shadowed_by_game_file(VisualPreset::SmoothHd, both),
            ["internal resolution", "anti-aliasing"]
        );
        assert!(shadowed_by_game_file(VisualPreset::Original, "[Core]\nA=1\n").is_empty());
        assert!(shadowed_by_game_file(VisualPreset::ClassicCrt, both).is_empty());
        let note = game_file_note(&["internal resolution", "anti-aliasing"]).unwrap();
        assert!(
            note.contains("internal resolution and the anti-aliasing"),
            "{note}"
        );
        assert!(game_file_note(&[]).is_none());
    }

    #[test]
    fn a_remembered_style_is_added_for_a_good_version_and_skipped_otherwise() {
        use crate::apollo::store::{DisplayChoice, set_display_choice_at};
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("display.json");
        set_display_choice_at(
            &store,
            &DisplayChoice::game(
                DOLPHIN_EMULATOR_ID,
                "GameCube",
                "GALE01",
                Some(VisualPreset::Balanced),
            ),
        )
        .unwrap();
        let mut args = vec![OsString::from("-e"), OsString::from("game.iso")];
        let applied = apply_remembered_dolphin_style(
            &store,
            "GameCube",
            "GALE01",
            Some("Dolphin 2509-1"),
            Some("[Video_Settings]\nMSAA=2\n"),
            &mut args,
        )
        .unwrap();
        assert_eq!(applied.shadowed, ["anti-aliasing"]);
        assert_eq!(args.len(), 6);
        assert_eq!(
            args[..2],
            [OsString::from("-e"), OsString::from("game.iso")]
        );
        let mut old = vec![OsString::from("-e")];
        assert!(
            apply_remembered_dolphin_style(
                &store,
                "GameCube",
                "GALE01",
                Some("Dolphin 5.0-21088"),
                None,
                &mut old
            )
            .is_none()
        );
        assert_eq!(old.len(), 1);
    }
}
