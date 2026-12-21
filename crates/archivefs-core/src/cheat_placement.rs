//! Where a cheat code belongs: what kind of code it is and, in plain steps,
//! which emulator menu takes it. One place, so the Museum, the Cheat Finder
//! and the saved cheats all say the same thing and nobody keeps a second copy.
//!
//! The steps describe RetroArch (the emulator EmuWiz plays most systems in).
//! They are instructions for typing a code in by hand; they never claim that
//! EmuWiz has applied anything.

/// What the code is, in words a person would search for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// "Game Genie code", "GameShark code", "Memory code"...
    pub kind: &'static str,
    /// Plain steps for putting the code in RetroArch.
    pub steps: Vec<String>,
    /// Extra honest caveats ("one line per code").
    pub notes: Vec<String>,
    /// Several codes joined with `+` must be entered as separate cheats.
    pub parts: Vec<String>,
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

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Game Genie letters for the NES (no vowels but A, E, O, U via the table).
fn is_nes_genie(s: &str) -> bool {
    matches!(s.len(), 6 | 8) && s.chars().all(|c| "APZLGITYEOXUKSVN".contains(c))
}

/// The family of code a text is, judged by its shape and the system.
fn kind_of(system: &str, code: &str) -> &'static str {
    let s = system.to_ascii_lowercase();
    let first = code.split('+').next().unwrap_or("").trim();
    let compact: String = first.chars().filter(|c| !c.is_whitespace()).collect();
    if let Some((addr, val)) = compact.split_once(':') {
        if is_hex(addr) && is_hex(val) {
            return "Memory code (address and value)";
        }
    }
    if s.contains("nintendo entertainment") || s.contains("famicom") {
        if is_nes_genie(&compact.to_ascii_uppercase()) {
            return "Game Genie code";
        }
    }
    if compact.len() == 9 && compact.as_bytes().get(4) == Some(&b'-') {
        return "Game Genie code";
    }
    if first.contains(' ')
        && first.split_whitespace().map(is_hex).all(|b| b)
        && s.contains("playstation")
    {
        return "GameShark code";
    }
    if is_hex(&compact) && compact.len() == 8 {
        if s.contains("super nintendo") {
            return "Pro Action Replay code";
        }
        if s.contains("game boy") {
            return "GameShark code";
        }
        return "Action Replay or GameShark code";
    }
    "Cheat code"
}

/// Where `code` belongs for a game on `system` (the catalogue's system name).
pub fn placement(system: &str, code: &str) -> Placement {
    let kind = kind_of(system, code);
    let parts: Vec<String> = code
        .split('+')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    let mut steps = vec![
        "Open the game in RetroArch with the same emulator core EmuWiz uses for it.".to_string(),
        "Open the RetroArch menu (F1), then Quick Menu, then Cheats.".to_string(),
        "Choose Add New Cheat to Top (or Load Cheat File to use a saved .cht file).".to_string(),
        if parts.len() > 1 {
            "Paste the first part into Code, give it a description, and turn it On. Repeat for each part.".to_string()
        } else {
            "Paste the code into Code, give it a description, and turn it On.".to_string()
        },
        "Choose Apply Changes. Some codes only take effect after a reset or when you change screen."
            .to_string(),
    ];
    let mut notes =
        vec!["A code only works for the exact game version it was made for.".to_string()];
    if parts.len() > 1 {
        notes.push(format!(
            "This is {} codes joined with +. Enter each one as its own cheat.",
            parts.len()
        ));
    }
    if kind.starts_with("Memory code") {
        notes.push(
            "A memory code writes one value; it only works in a core that gives RetroArch the memory map."
                .to_string(),
        );
        steps.truncate(5);
    }
    Placement {
        kind,
        steps,
        notes,
        parts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multi_part_game_genie_code_is_split_into_cheats() {
        let p = placement("Sega - Mega Drive - Genesis", "ATBT-AA5G+A4GA-L5EW");
        assert_eq!(p.kind, "Game Genie code");
        assert_eq!(p.parts, vec!["ATBT-AA5G", "A4GA-L5EW"]);
        assert!(p.notes.iter().any(|n| n.contains("2 codes")));
        assert!(p.text().contains("Cheats"));
    }

    #[test]
    fn a_playstation_code_is_a_gameshark_code() {
        let p = placement("Sony - PlayStation", "800C3404 0002");
        assert_eq!(p.kind, "GameShark code");
        assert_eq!(p.parts.len(), 1);
    }

    #[test]
    fn an_address_value_code_is_a_memory_code_and_is_honest_about_cores() {
        let p = placement("Sega - Mega Drive - Genesis", "FFFA4C:01");
        assert!(p.kind.starts_with("Memory code"));
        assert!(p.notes.iter().any(|n| n.contains("memory map")));
    }

    #[test]
    fn the_steps_never_claim_emuwiz_applied_anything() {
        let p = placement("Nintendo - Game Boy", "01FF4CD0");
        let t = p.text().to_lowercase();
        assert!(!t.contains("emuwiz has") && !t.contains("applied for you"));
        assert_eq!(p.kind, "GameShark code");
    }
}
