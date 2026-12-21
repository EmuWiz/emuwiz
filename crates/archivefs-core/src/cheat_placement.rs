//! Where a cheat code belongs, in plain steps for typing it in by hand.
//!
//! Decided only from what is known about the code: the format it is recorded
//! in and the emulator core it was tested on. Never from the console's name: one
//! console's codes come in several formats and play in several emulators, so a
//! code with no known place says so. Nothing here claims EmuWiz applied it.

/// What is known about one code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CodeFacts<'a> {
    /// The recorded format (`retroarch_cht`, `gameshark`, ...); empty when unknown.
    pub format: &'a str,
    /// The RetroArch core it was tested on, as RetroArch names it.
    pub tested_core: Option<&'a str>,
}

/// Where one code goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub kind: &'static str,
    pub steps: Vec<String>,
    /// How sure this is, and what to watch for.
    pub notes: Vec<String>,
}

impl Placement {
    /// The steps as one block of text, ready to copy.
    pub fn text(&self) -> String {
        let mut out = format!("{}\n", self.kind);
        for (i, step) in self.steps.iter().enumerate() {
            out.push_str(&format!("{}. {step}\n", i + 1));
        }
        for note in &self.notes {
            out.push_str(&format!("{note}\n"));
        }
        out
    }
}

/// Where `code` goes.
pub fn placement(facts: CodeFacts<'_>, code: &str) -> Placement {
    let kind = match facts.format {
        "retroarch_cht" => "RetroArch cheat code",
        "gameshark" => "GameShark code",
        "action_replay" => "Action Replay code",
        "game_genie" => "Game Genie code",
        "memory_address" => "Memory address",
        _ => "Cheat code",
    };
    let mut steps = Vec::new();
    let mut notes = Vec::new();
    if facts.format == "retroarch_cht" {
        steps.push(match facts.tested_core {
            Some(core) => format!("Start the game in RetroArch with the {core} core."),
            None => "Start the game in RetroArch.".to_string(),
        });
        steps.extend(
            [
                "Press F1 for the menu, then choose Quick Menu, Cheats, Add New Cheat to Top.",
                "Open the new cheat, paste the whole code into Code, and switch Enabled on.",
                "Go back and choose Apply Changes. Some codes only work after a restart from the \
                 Quick Menu.",
            ]
            .map(String::from),
        );
        if facts.tested_core.is_none() {
            notes.push(
                "Not tested here: it is recorded as a RetroArch cheat, but nobody here has seen it \
                 work, and it may need a particular core."
                    .to_string(),
            );
        }
    } else if facts.format == "memory_address" {
        notes.push(
            "This is a place in the game's memory, for a cheat finder. It is not a code to type \
             into a cheat menu."
                .to_string(),
        );
    } else {
        notes.push(
            "Not tested here, and EmuWiz does not know which emulator takes it. Look for Cheats in \
             the menu of the emulator you play this game in."
                .to_string(),
        );
    }
    if code.trim().contains(['+', ';', '\n']) {
        notes.push(
            "Every part belongs together: paste all of it as one cheat, exactly as it is written."
                .to_string(),
        );
    }
    notes.push("A code only works for the exact game version it was made for.".to_string());
    Placement { kind, steps, notes }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(format: &str, tested_core: Option<&str>, code: &str) -> Placement {
        placement(
            CodeFacts {
                format,
                tested_core,
            },
            code,
        )
    }

    /// `D001E0D0+0004+...` is one conditional code: in pieces it is broken.
    #[test]
    fn a_compound_code_is_kept_whole() {
        for code in [
            "D001E0D0+0004+800B9D00+0101",
            "D001E0D0 0004\n800B9D00 0101",
            "030-4EB-E6A;C53-D8F-2AC",
        ] {
            let text = at("retroarch_cht", None, code).text();
            assert!(text.contains("paste all of it as one cheat"), "{text}");
        }
        assert!(
            !at("retroarch_cht", None, "FFFA4C:01")
                .text()
                .contains("Every part")
        );
    }

    #[test]
    fn a_tested_code_names_its_core_and_an_untested_one_says_so() {
        let tested = at("retroarch_cht", Some("Genesis Plus GX"), "ATBT-AA5G").text();
        assert!(tested.contains("with the Genesis Plus GX core"), "{tested}");
        assert!(!tested.contains("Not tested"), "{tested}");
        assert!(
            at("retroarch_cht", None, "0050:00")
                .text()
                .contains("Not tested here")
        );
    }

    /// Only the recorded format can name RetroArch.
    #[test]
    fn a_code_of_another_format_is_never_sent_to_retroarch() {
        for format in [
            "gameshark",
            "action_replay",
            "game_genie",
            "memory_address",
            "",
        ] {
            let p = at(format, None, "8018EDEF 0002");
            assert!(p.steps.is_empty(), "{format}");
            assert!(!p.text().contains("RetroArch"), "{format}");
        }
    }
}
