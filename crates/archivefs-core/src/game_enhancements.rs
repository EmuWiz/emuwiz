//! What a game's enhancement presets would change, worked out before
//! anything is written (BigBrain's presets data, owner rules 2026-12-17).
//!
//! Pure: no file is read or written here. [`plan`] turns a preset and the
//! values the game's own file holds now into the changes to hand to
//! [`crate::retroarch_game_options`], which journals and backs them up.
//!
//! Rules kept here:
//! - Widescreen is its own switch ([`widescreen_plan`]); no preset (Maximum
//!   included) touches it.
//! - "Original experience" sets the core's own defaults. It is not the same
//!   as restoring the player's earlier file (the journal does that).
//! - GPU work is an estimate of pixel work, never a frame-rate promise.

use std::collections::BTreeMap;

use serde::Deserialize;

const DATA: &str = include_str!("../data/enhancement-presets.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Preset {
    Original,
    Enhanced,
    Smooth,
    Maximum,
}

impl Preset {
    pub const ALL: [Self; 4] = [Self::Original, Self::Enhanced, Self::Smooth, Self::Maximum];

    fn key(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Enhanced => "enhanced",
            Self::Smooth => "smooth",
            Self::Maximum => "maximum",
        }
    }

    /// The label the page shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original experience",
            Self::Enhanced => "Enhanced graphics",
            Self::Smooth => "Smooth performance",
            Self::Maximum => "Maximum quality",
        }
    }
}

#[derive(Debug, Deserialize)]
struct File {
    cores: BTreeMap<String, CoreEntry>,
}

#[derive(Debug, Deserialize)]
struct CoreEntry {
    presets: BTreeMap<String, PresetEntry>,
    #[serde(default)]
    widescreen: Option<Widescreen>,
    #[serde(default)]
    restart_keys: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct PresetEntry {
    values: BTreeMap<String, String>,
    /// `null` when the core has no resolution step to estimate.
    relative_gpu_pixel_work_vs_original: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Widescreen {
    pub option_key: String,
    pub value_on: String,
    pub value_off: String,
    pub risk: String,
    #[serde(default)]
    pub restart_needed: bool,
}

/// What applying one preset (or the widescreen switch) would do.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Only the options whose value would actually change.
    pub changes: BTreeMap<String, String>,
    /// Pixel work compared with Original (an estimate, not a frame rate).
    pub relative_gpu_work: Option<f64>,
    /// The game must be closed and reopened for this to take effect.
    pub restart_needed: bool,
    /// Already as asked: nothing to write.
    pub already_set: bool,
}

fn file() -> File {
    // The data is part of the program; a bad file is a build-time mistake
    // that the test below catches.
    serde_json::from_str(DATA).unwrap_or(File {
        cores: BTreeMap::new(),
    })
}

/// The presets table key: `flycast`, or `dolphin@fp` for a Flatpak build.
pub fn core_key(core: &str, flatpak: bool) -> String {
    if flatpak {
        format!("{core}@fp")
    } else {
        core.to_string()
    }
}

/// Which presets this core has data for, in display order. Empty when the
/// core is not known (the page then says so; it never guesses).
pub fn available(key: &str) -> Vec<Preset> {
    let file = file();
    let Some(core) = file.cores.get(key) else {
        return Vec::new();
    };
    Preset::ALL
        .into_iter()
        .filter(|p| core.presets.contains_key(p.key()))
        .collect()
}

/// The widescreen switch for this core, when it has one.
pub fn widescreen(key: &str) -> Option<Widescreen> {
    file().cores.get(key)?.widescreen.clone()
}

/// What `preset` would change given `current` (the values the game's own
/// file holds now; an option it does not hold uses the core's default, so
/// it counts as different from any explicit value).
pub fn plan(key: &str, preset: Preset, current: &BTreeMap<String, String>) -> Option<Plan> {
    let file = file();
    let core = file.cores.get(key)?;
    let entry = core.presets.get(preset.key())?;
    let widescreen_key = core.widescreen.as_ref().map(|w| w.option_key.as_str());
    let changes: BTreeMap<String, String> = entry
        .values
        .iter()
        // A preset never decides widescreen, even if the data listed it.
        .filter(|(k, _)| Some(k.as_str()) != widescreen_key)
        .filter(|(k, v)| current.get(*k) != Some(*v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let restart_needed = changes.keys().any(|k| core.restart_keys.contains(k));
    Some(Plan {
        already_set: changes.is_empty(),
        changes,
        relative_gpu_work: entry.relative_gpu_pixel_work_vs_original,
        restart_needed,
    })
}

/// Turning widescreen on or off for this game only.
pub fn widescreen_plan(key: &str, on: bool, current: &BTreeMap<String, String>) -> Option<Plan> {
    let file = file();
    let core = file.cores.get(key)?;
    let w = core.widescreen.as_ref()?;
    let wanted = if on { &w.value_on } else { &w.value_off };
    let mut changes = BTreeMap::new();
    if current.get(&w.option_key) != Some(wanted) {
        changes.insert(w.option_key.clone(), wanted.clone());
    }
    Some(Plan {
        already_set: changes.is_empty(),
        changes,
        relative_gpu_work: None,
        restart_needed: w.restart_needed,
    })
}

/// Which preset the current values match exactly, if any (otherwise the page
/// shows "Custom settings").
pub fn matching_preset(key: &str, current: &BTreeMap<String, String>) -> Option<Preset> {
    Preset::ALL
        .into_iter()
        .filter(|p| *p != Preset::Original)
        .find(|p| plan(key, *p, current).is_some_and(|plan| plan.already_set))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn the_data_loads_and_knows_the_ten_cores() {
        assert_eq!(file().cores.len(), 10);
        assert_eq!(available("dolphin@fp").len(), 4);
        assert_eq!(available("genesis_plus_gx"), vec![Preset::Original]);
        assert!(available("unknown_core").is_empty());
    }

    #[test]
    fn no_preset_ever_turns_widescreen_on() {
        let file = file();
        for (key, core) in &file.cores {
            let Some(w) = &core.widescreen else { continue };
            for (name, preset) in &core.presets {
                assert!(
                    !preset.values.contains_key(&w.option_key),
                    "{key} preset {name} sets the widescreen option"
                );
            }
        }
        // And the plan filters it even if some data listed it.
        let p = plan("dolphin@fp", Preset::Maximum, &BTreeMap::new()).unwrap();
        assert!(!p.changes.contains_key("dolphin_widescreen_hack"));
    }

    #[test]
    fn a_preset_lists_only_what_would_change() {
        let now = map(&[("dolphin_efb_scale", "2")]);
        let p = plan("dolphin@fp", Preset::Enhanced, &now).unwrap();
        assert!(!p.changes.contains_key("dolphin_efb_scale"));
        assert_eq!(p.changes["dolphin_max_anisotropy"], "2");
        let again = {
            let mut all = now.clone();
            all.extend(p.changes.clone());
            plan("dolphin@fp", Preset::Enhanced, &all).unwrap()
        };
        assert!(again.already_set);
    }

    #[test]
    fn work_is_an_estimate_and_original_is_the_baseline() {
        let o = plan("dolphin@fp", Preset::Original, &BTreeMap::new()).unwrap();
        assert_eq!(o.relative_gpu_work, Some(1.0));
        let m = plan("dolphin@fp", Preset::Maximum, &BTreeMap::new()).unwrap();
        assert_eq!(m.relative_gpu_work, Some(16.0));
        // A core with no resolution step gives no estimate, never a made-up one.
        let g = plan("genesis_plus_gx", Preset::Original, &BTreeMap::new()).unwrap();
        assert_eq!(g.relative_gpu_work, None);
    }

    #[test]
    fn a_restart_is_flagged_only_when_a_changed_option_needs_one() {
        let p = plan("pcsx2", Preset::Maximum, &BTreeMap::new()).unwrap();
        assert!(p.restart_needed);
        let q = plan("pcsx2", Preset::Maximum, &{
            let mut all = BTreeMap::new();
            all.extend(p.changes.clone());
            all
        })
        .unwrap();
        assert!(!q.restart_needed && q.already_set);
        assert!(
            !plan("dolphin@fp", Preset::Maximum, &BTreeMap::new())
                .unwrap()
                .restart_needed
        );
    }

    #[test]
    fn widescreen_is_its_own_switch() {
        let on = widescreen_plan("dolphin@fp", true, &BTreeMap::new()).unwrap();
        assert_eq!(on.changes["dolphin_widescreen_hack"], "enabled");
        let already = widescreen_plan(
            "dolphin@fp",
            true,
            &map(&[("dolphin_widescreen_hack", "enabled")]),
        )
        .unwrap();
        assert!(already.already_set);
        assert!(widescreen_plan("snes9x", true, &BTreeMap::new()).is_none());
    }

    #[test]
    fn current_values_are_named_a_preset_only_on_an_exact_match() {
        let enhanced = plan("dolphin@fp", Preset::Enhanced, &BTreeMap::new()).unwrap();
        assert_eq!(
            matching_preset("dolphin@fp", &enhanced.changes),
            Some(Preset::Enhanced)
        );
        assert_eq!(matching_preset("dolphin@fp", &BTreeMap::new()), None);
    }
}
