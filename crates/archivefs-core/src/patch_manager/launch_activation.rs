//! How a hidden feature is switched on, as checked data (never a script).
//!
//! A discovery may carry several [`ActivationMethod`]s. Each is an ordered
//! list of steps every emulator runner can be asked about: [`runner_can`] is
//! the ONE place that says which steps a runner carries out. A method with a
//! step that is unknown, malformed or not supported is never half carried
//! out; the discovery then stays a guided or documented one.
use serde::Deserialize;

/// The standalone MAME runner's name in a launch block.
pub const MAME: &str = "mame";

const MAX_METHODS: usize = 4;
const MAX_STEPS: usize = 1024;
/// One hour at 60 frames a second: "for the whole session".
pub const MAX_FRAME: u32 = 216_000;

/// One checked step. Frames count from power-on.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActivationStep {
    /// A cabinet (DIP) switch, set at power-on.
    Switch {
        port: String,
        mask: u32,
        value: u32,
        #[serde(default)]
        name: String,
    },
    /// A button held for a number of frames.
    Press {
        at: u32,
        frames: u32,
        port: String,
        mask: u32,
        #[serde(default)]
        name: String,
    },
    /// A value written into the running game: once (`first == last`) or every
    /// frame. `area` is `memory` or the name of a loaded program area (the
    /// copy in the emulator's memory, never a file).
    Write {
        first: u32,
        last: u32,
        area: String,
        address: u32,
        /// Width in bytes: 1, 2 or 4.
        width: u8,
        value: u32,
        /// What must be there before the first write; anything else stops.
        #[serde(default)]
        expect: Option<u32>,
        /// Only while the processor runs below this address (the game's own
        /// code, not the machine's start-up program).
        #[serde(default)]
        below: Option<u32>,
    },
    /// A soft reset.
    Restart { at: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationMethod {
    /// Whether the frames must be met exactly. A runner that can only aim
    /// roughly by time must not take such a method.
    #[serde(default = "exact")]
    pub exact_frames: bool,
    pub actions: Vec<ActivationStep>,
}

fn exact() -> bool {
    true
}

/// A method this build understands, or anything else (kept, never used).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum LaunchMethod {
    Known(ActivationMethod),
    Unknown(serde_json::Value),
}

/// Whether the runner named `core` carries out this step.
#[must_use]
pub fn runner_can(core: &str, step: &ActivationStep, exact_frames: bool) -> bool {
    // MAME is driven frame by frame and takes every kind of step. Other
    // runners are added here when they carry steps out.
    let _ = (step, exact_frames);
    core == MAME
}

fn plain_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":_.-".contains(&b))
}

fn step_problem(step: &ActivationStep) -> Option<&'static str> {
    let frame = |f: u32| (1..=MAX_FRAME).contains(&f);
    let name_ok = |n: &str| n.len() <= 64 && !n.chars().any(char::is_control);
    let fine = match step {
        ActivationStep::Switch {
            port,
            mask,
            value,
            name,
        } => {
            if !plain_tag(port) || !name_ok(name) {
                return Some("a control name is not plain");
            }
            *mask != 0 && value & !mask == 0
        }
        ActivationStep::Press {
            at,
            frames,
            port,
            mask,
            name,
        } => {
            if !plain_tag(port) || !name_ok(name) {
                return Some("a control name is not plain");
            }
            *mask != 0 && frame(*at) && frame(*frames)
        }
        ActivationStep::Write {
            first,
            last,
            area,
            address,
            width,
            value,
            expect,
            ..
        } => {
            if !plain_tag(area) {
                return Some("a memory area name is not plain");
            }
            let max = match width {
                1 => u32::from(u8::MAX),
                2 => u32::from(u16::MAX),
                4 => u32::MAX,
                _ => return Some("a write is not 1, 2 or 4 bytes wide"),
            };
            if *value > max || expect.is_some_and(|e| e > max) {
                return Some("a value does not fit its width");
            }
            // A change to the loaded program is only made over known bytes.
            frame(*first)
                && frame(*last)
                && first <= last
                && address.checked_add(u32::from(*width) - 1).is_some()
        }
        ActivationStep::Restart { at } => frame(*at),
    };
    (!fine).then_some("a step is out of range")
}

/// A loaded program area may only be changed over bytes that were checked. A
/// write that does not say what it replaces is allowed only after one that
/// does, at the same place: listed before it, starting no later, and not held
/// back by a `below` condition the later one does not share.
fn unchecked_program_write(steps: &[ActivationStep]) -> bool {
    let mut checked = Vec::new();
    for step in steps {
        if let ActivationStep::Write {
            first,
            area,
            address,
            width,
            expect,
            below,
            ..
        } = step
            && area != "memory"
        {
            let place = (area, address, width);
            if expect.is_some() {
                checked.push((place, *first, *below));
            } else if !checked.iter().any(|(at, from, only)| {
                *at == place && from <= first && (only.is_none() || only == below)
            }) {
                return true;
            }
        }
    }
    false
}

/// Why the methods cannot be accepted, or `None`.
pub(super) fn methods_problem(methods: &[LaunchMethod]) -> Option<String> {
    if methods.len() > MAX_METHODS {
        return Some("too many ways to switch it on".into());
    }
    for method in methods {
        let LaunchMethod::Known(method) = method else {
            // Made for a newer EmuWiz: not an error, simply not usable here.
            continue;
        };
        if method.actions.is_empty() || method.actions.len() > MAX_STEPS {
            return Some("the list of steps is empty or too long".into());
        }
        if let Some(why) = method.actions.iter().find_map(step_problem) {
            return Some(why.into());
        }
        if unchecked_program_write(&method.actions) {
            return Some("a program change does not say what it replaces".into());
        }
    }
    None
}

/// The first method the runner can carry out completely.
pub(super) fn usable<'a>(core: &str, methods: &'a [LaunchMethod]) -> Option<&'a ActivationMethod> {
    methods.iter().find_map(|method| match method {
        LaunchMethod::Known(m)
            if !m.actions.is_empty()
                && m.actions
                    .iter()
                    .all(|step| runner_can(core, step, m.exact_frames)) =>
        {
            Some(m)
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::super::known_discoveries::{KnownLaunch, LaunchRefusal};

    fn launch(core: &str, actions: &str) -> KnownLaunch {
        serde_json::from_str(&format!(
            r#"{{"core":"{core}","core_version":"0.264","machine":"guardian",
                "rom_sha1":"3837f44cda784b466c9a2d99df70d77c322b97a0",
                "methods":[{{"actions":[{actions}]}}]}}"#
        ))
        .unwrap()
    }

    const PATCH: &str = r#"{"do":"write","first":1200,"last":1200,"area":":maincpu","address":112462,"width":2,"value":20081,"expect":17004}"#;

    #[test]
    fn every_kind_of_step_is_accepted_for_mame() {
        let all = format!(
            r#"{{"do":"switch","port":":DSW1","mask":4,"value":0}},{{"do":"restart","at":2}},
               {{"do":"press","at":10,"frames":6,"port":":IN0","mask":1024,"name":"P1 Button 1"}},
               {{"do":"write","first":300,"last":216000,"area":"memory","address":1113728,"width":2,"value":65535,"below":12582912}},{PATCH}"#
        );
        let launch = launch("mame", &all);
        assert_eq!(launch.validate(), Ok(()));
        assert_eq!(launch.activation().unwrap().actions.len(), 5);
    }

    #[test]
    fn a_malformed_step_refuses_the_whole_recipe() {
        for bad in [
            r#"{"do":"write","first":1,"last":1,"area":"memory","address":1,"width":3,"value":1}"#,
            r#"{"do":"write","first":1,"last":1,"area":"memory","address":1,"width":1,"value":256}"#,
            r#"{"do":"write","first":9,"last":1,"area":"memory","address":1,"width":1,"value":1}"#,
            r#"{"do":"write","first":1,"last":1,"area":"memory","address":4294967295,"width":2,"value":1}"#,
            // A program change that does not say what it replaces.
            r#"{"do":"write","first":1,"last":1,"area":":maincpu","address":1,"width":1,"value":1}"#,
            r#"{"do":"press","at":0,"frames":6,"port":":IN0","mask":1}"#,
            r#"{"do":"press","at":1,"frames":216001,"port":":IN0","mask":1}"#,
            r#"{"do":"press","at":1,"frames":6,"port":":IN0|restart","mask":1}"#,
            r#"{"do":"switch","port":":DSW","mask":1,"value":2}"#,
            r#"{"do":"restart","at":0}"#,
        ] {
            assert!(
                matches!(
                    launch("mame", bad).validate(),
                    Err(LaunchRefusal::Method(_))
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_later_listed_check_never_covers_an_earlier_write() {
        let at = |first: u32, extra: &str| {
            format!(
                r#"{{"do":"write","first":{first},"last":{first},"area":":maincpu","address":112462,"width":2,"value":1{extra}}}"#
            )
        };
        let checked = r#","expect":17004"#;
        let covered = format!("{},{}", at(5, checked), at(9, ""));
        assert_eq!(launch("mame", &covered).validate(), Ok(()));
        for uncovered in [
            // Checked at frame 100, but the unchecked write runs at frame 1.
            format!("{},{}", at(100, checked), at(1, "")),
            // The check may be skipped; the write after it is not.
            format!(
                "{},{}",
                at(5, r#","expect":17004,"below":12582912"#),
                at(9, "")
            ),
        ] {
            assert!(
                matches!(
                    launch("mame", &uncovered).validate(),
                    Err(LaunchRefusal::Method(_))
                ),
                "{uncovered}"
            );
        }
    }

    #[test]
    fn a_step_from_a_newer_emuwiz_is_kept_but_never_carried_out() {
        for newer in [
            r#"{"do":"speak","text":"hello"}"#.to_string(),
            PATCH.replace(r#""width""#, r#""unless":1,"width""#),
        ] {
            let launch = launch("mame", &newer);
            assert!(launch.activation().is_none(), "{newer}");
        }
    }

    #[test]
    fn a_runner_that_cannot_do_the_steps_offers_nothing() {
        let launch = launch("fceumm_libretro", PATCH);
        assert_eq!(launch.validate(), Ok(()));
        assert!(launch.activation().is_none());
    }
}
