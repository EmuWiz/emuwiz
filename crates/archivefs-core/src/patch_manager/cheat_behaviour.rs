//! One answer to "what does Off really do for this code on this core build?"
//!
//! Cores differ: some release a cheat when the frontend resets the cheat list,
//! some keep forcing it, and the difference can depend on the code kind and on
//! the exact build. This module is the single place that says which, so Game
//! Details, the Cheats Centre and Museum Explore show the same thing.
//!
//! Rules (owner, 2026-12-13): "Off" is shown only for a build and code kind
//! where switching off was measured to work. Anything not measured is
//! `Untested`, never plain Off. A restart is never offered until the
//! save-safe restart exists (`restart_offered` stays false).
//!
//! Two sources, in this order. First what this build proved about itself in an
//! automatic capability check ([`ProbeAnswer`], from the shared build store):
//! an updated or never-seen core gets its answer without a source change.
//! Otherwise the measured table below, which is existing evidence about exact
//! files and not a list of the only builds allowed.
//!
//! The table's evidence: PANDORA's direct per-build tests
//! (`~/rosetta-collection/discoveries/core-cheat-off-tests.md`, one libretro
//! session per cell, core SHA-256 keyed). The way to switch a code off is
//! always RetroArch's own: reset the cheat list, then re-send only the codes
//! that stay on (`cheat_manager_apply_cheats`); a code is never sent with
//! `enabled = false`, which several cores ignore.

use serde::Serialize;

/// What a code does to the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeFormat {
    /// Forces values into memory (GameShark, Action Replay, CodeBreaker, address:value).
    Memory,
    /// Changes the game program (Game Genie, ROM patches).
    Patch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeKind {
    /// Keeps forcing a value while on.
    Continuous,
    /// Done once when activated (for example a developer-menu code).
    OneTime,
}

/// What an automatic check found about "stops when switched off" for this
/// build and code format. A check that could not run is `None`, not a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeAnswer<'a> {
    Works,
    /// Player-safe text saying why.
    Fails(&'a str),
}

/// The question: this code, on this core build.
#[derive(Debug, Clone, Copy)]
pub struct CheatQuestion<'a> {
    /// SHA-256 of the exact core file, lower case hex; `None` when not known.
    pub core_sha256: Option<&'a str>,
    pub format: CodeFormat,
    pub kind: CodeKind,
    /// A code made of several parts that must all apply or none (see `cheat_code_form`).
    pub multi_part: bool,
    /// This build's own result, which wins over the table.
    pub probed_off: Option<ProbeAnswer<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheatSupport {
    Working,
    Unsupported,
    Untested,
    KnownFaulty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OffBehaviour {
    /// Measured: switching it off while playing stops it.
    Live,
    /// Measured: stays on until the game is restarted without it.
    AfterRestart,
    /// A one-time code has nothing to switch off.
    OneTime,
    /// Not measured for this build.
    Untested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OffMethod {
    /// Reset the core's cheat list, re-send the remaining enabled codes numbered from 0.
    ResetAndResend,
    /// Only a restart without the code stops it.
    RestartWithout,
    /// Nothing to do (one-time) or not known.
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheatBehaviour {
    pub support: CheatSupport,
    pub off: OffBehaviour,
    pub off_method: OffMethod,
    /// Can this build switch on a cheat that was off when the game started? Not
    /// measured yet for any build, so `Untested`.
    pub turn_on_live: OffBehaviour,
    /// Plain text for the player when something is wrong with this build.
    pub fault: Option<String>,
    /// Whether a controlled restart may be offered. False until the save-safe
    /// restart (battery save copied, state taken last, contents compared) is accepted.
    pub restart_offered: bool,
    /// Said once: Off stops the forcing but does not undo what the code already wrote.
    pub reversal_note: Option<&'static str>,
}

pub const REVERSAL_NOTE: &str = "Switching a cheat off stops it. Values it already wrote (lives, items) stay until the game changes them.";
const FAULT_STAYS_ON: &str =
    "This version of the emulator keeps this kind of code active after it is switched off.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reset {
    Released,
    Faulty,
}

/// (core SHA-256, version as measured, memory codes, program patches); `None` = not measured
/// or the games disagreed.
type Row = (&'static str, &'static str, Option<Reset>, Option<Reset>);

const MEASURED: &[Row] = &[
    (
        "c718ba34de4548937bce76efbd4130399c6c5fb25c335833080b391b92034674",
        "Beetle PSX 0.9.44.1 82d8e05",
        Some(Reset::Released),
        None,
    ),
    (
        "894bd16201f20f33e9680174bbeee737dd9cc7b4ac3c157510fb555ff114e0f2",
        "DeSmuME git 8f6b32c",
        Some(Reset::Released),
        None,
    ),
    (
        "9be9deeb159c7898944c688dcb414f4cfdaff73276db493c8890577a2099dcf6",
        "FCEUmm (SVN) 236ccdf",
        None,
        Some(Reset::Released),
    ),
    (
        "5427caf053dc4e4fb2b3da004d45e738bd36e011442f38c87b2a8fe8d653fd13",
        "Gambatte v0.5.0",
        Some(Reset::Faulty),
        Some(Reset::Faulty),
    ),
    (
        "b8fba61ecbb840723a7c64d771196b37931c50ba4d98874cccedfd69a8aa27a6",
        "Gambatte v0.5.0-netlink d9d6cd0",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "79c9ba9382865249330da0f0c19798e007c050b9b191698cce421c65ae8c3e48",
        "Gearboy 3.8.15-9-g64f5173",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "d7e2061acfb0eb47a62ffaf71cc10d0f2d6c4a31169c619c9e9bf91673c94cbd",
        "Gearboy 3.8.6-8-ga642d91",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "128a4b1aa10a553a94681ff0c2c905b3e30dce31be2d7f0a0fb7077c6b117b24",
        "Gearsystem 3.9.18-8-g2537529",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "68992943f631a305301ed1d1bf36409db51617e743b0c5fd627bf760a614361c",
        "Gearsystem 3.9.9-9-g018c248",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "6c2d445e98cbc35456980eb20f8051ee7bd904ae5f9bb986b4f620802afa169a",
        "Genesis Plus GX v1.7.4 20221128",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "30abab06a9e1cfc26766a864fab83ee986cec1d6156c48dec13f9d03b46b2a6c",
        "Genesis Plus GX v1.7.4 c2838c7",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "552f8ab6ac1fd08bd555f589eb999be73a469c79ccfa929f884adb2cf3366b43",
        "Mesen 0.9.9",
        None,
        Some(Reset::Released),
    ),
    (
        "d43d7875316dc3f505ec160d5d34cc541fa899225c9227fed839697a7936cb5a",
        "Mesen-S 0.4.0",
        None,
        Some(Reset::Released),
    ),
    (
        "17b4dac19959b198253504286e31ef2b5d41ec7defd6027a6e6f11d5d2d1adf3",
        "Nestopia 1.99.0 5265136",
        Some(Reset::Released),
        None,
    ),
    (
        "a2c81f43b64ac51ef1f9210f878a32c1a172845ac2f382a3d7898badcc2bb884",
        "PCSX-ReARMed r26 8625c39",
        Some(Reset::Released),
        None,
    ),
    (
        "b03906cd7dda980452dcbeb89230ba8ff5c87917275fec755d928274e78cca53",
        "PicoDrive 2.05-ab02114",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "7ae16ad3744f22e81b9bc57cf45e1ec336656aab4897412855ce4a4c93e920ed",
        "PicoDrive 2.05-f0d4a01",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "9d3106f176219204e13e354980b6d58913738326827aa0a6f591e0e6abfdd14c",
        "Snes9x 1.61",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "29808eb21e344e89e47b539804c6afd54655ccb29be1b35f34abd446b231e096",
        "Snes9x 1.63 890b5d4",
        Some(Reset::Released),
        Some(Reset::Released),
    ),
    (
        "66514510dd4c73c14e7a31a2cdc08dc4f5cda9ac500e38a46e862849ba4662f3",
        "SwanStation 1.0.0 6269727",
        Some(Reset::Released),
        None,
    ),
    (
        "b0dcc6c4f939fe814693a59d03895ab8a8ba8d3c2cc1e84bb79c14d33de9899e",
        "SwanStation 1.0.0 7f69c19",
        Some(Reset::Released),
        None,
    ),
    (
        "1032c1a7ec0a0ed150b096a493ad0bcc6fd887c6df593b62b272798fb367eb6e",
        "bsnes-mercury v094 (Accuracy)",
        None,
        Some(Reset::Released),
    ),
    (
        "68778a54c2d3fad947c8dd97e3ad3e4605d4aaca7bee3f2f469948a6508d1aec",
        "bsnes-mercury v094 (Accuracy) 79d7f9d",
        None,
        Some(Reset::Released),
    ),
    (
        "c0ed89636fc69d88facf9eab2ddb548ed1724338e7d9dc3783036b32d52fe313",
        "gpSP v1.1.0-2db57b1",
        Some(Reset::Released),
        None,
    ),
    (
        "3c3ef406b06258e1b84b68b71a4416705c91e2efcf4c00e013aba86928f6a7b0",
        "gpSP v1.1.0-8d268a6",
        Some(Reset::Released),
        None,
    ),
    (
        "50a9a4c53a5ea8c9a308c6c67d5d945deabac4365b8c4d82f4b7cee325a8c334",
        "mGBA 0.10.2",
        Some(Reset::Released),
        Some(Reset::Faulty),
    ),
    (
        "768921964037e0a40e8eab9e0d6eccad1b8a13d74bc37e9cae5543bb167d18c4",
        "mGBA 0.11-219-e31759b",
        Some(Reset::Released),
        Some(Reset::Faulty),
    ),
    (
        "a217ebd98a68745591cf68bdf35342d73b9044f2a3e6a6071c165dc632ae7cf9",
        "melonDS DS 1.3.1",
        Some(Reset::Released),
        None,
    ),
];

fn row(sha: &str) -> Option<&'static Row> {
    MEASURED.iter().find(|r| r.0 == sha)
}

pub fn cheat_behaviour(q: &CheatQuestion<'_>) -> CheatBehaviour {
    let untested = |support| CheatBehaviour {
        support,
        off: OffBehaviour::Untested,
        off_method: OffMethod::None,
        turn_on_live: OffBehaviour::Untested,
        fault: None,
        restart_offered: false,
        reversal_note: Some(REVERSAL_NOTE),
    };
    if q.kind == CodeKind::OneTime {
        return CheatBehaviour {
            support: CheatSupport::Untested,
            off: OffBehaviour::OneTime,
            ..untested(CheatSupport::Untested)
        };
    }
    let found = match q.probed_off {
        Some(ProbeAnswer::Works) => Some((Reset::Released, None)),
        Some(ProbeAnswer::Fails(why)) => Some((Reset::Faulty, Some(why))),
        None => q.core_sha256.and_then(row).and_then(|r| {
            match q.format {
                CodeFormat::Memory => r.2,
                CodeFormat::Patch => r.3,
            }
            .map(|reset| (reset, None))
        }),
    };
    match found {
        Some((Reset::Released, _)) => CheatBehaviour {
            support: CheatSupport::Working,
            off: OffBehaviour::Live,
            off_method: OffMethod::ResetAndResend,
            ..untested(CheatSupport::Working)
        },
        Some((Reset::Faulty, why)) => CheatBehaviour {
            support: CheatSupport::KnownFaulty,
            off: OffBehaviour::AfterRestart,
            off_method: OffMethod::RestartWithout,
            fault: Some(why.unwrap_or(FAULT_STAYS_ON).to_string()),
            ..untested(CheatSupport::KnownFaulty)
        },
        None => untested(CheatSupport::Untested),
    }
}

#[cfg(test)]
mod tests;
