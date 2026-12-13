//! A small emulator-neutral list of the enhancements one game can have
//! (widescreen, a higher frame rate, other named patches), so every emulator's
//! finder fills the same type and the interface draws one list for all of them.
//!
//! Nothing here reads or writes a file: each emulator module finds its own
//! patches and returns an [`EnhancementList`].

/// What an enhancement does for the person, not how the emulator stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnhancementKind {
    Widescreen,
    FrameRate,
    Other,
}

/// Whether the emulator is using an enhancement for this game right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnhancementState {
    Off,
    On,
    /// The person switched it off in the emulator itself; EmuWiz leaves that.
    TurnedOffByYou,
}

/// How sure the match to this exact game is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confidence {
    /// Serial and checksum both match: safe to switch on.
    Exact,
    /// Close but not proven (the text says why): shown, never applied.
    Suggestion(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enhancement {
    /// The emulator's own name for it, the exact text it is switched on by.
    pub id: String,
    /// Plain words for the person.
    pub title: String,
    pub details: Option<String>,
    pub kind: EnhancementKind,
    pub state: EnhancementState,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnhancementList {
    pub emulator: &'static str,
    /// Where the patches came from, for the technical details.
    pub source: String,
    pub confidence: Confidence,
    pub items: Vec<Enhancement>,
    /// Things worth saying once for the whole list.
    pub notes: Vec<String>,
}

impl EnhancementList {
    /// Only an exact match may be switched on.
    pub fn can_apply(&self) -> bool {
        self.confidence == Confidence::Exact && !self.items.is_empty()
    }
}

/// Classifies an emulator's patch name.
pub fn classify(label: &str) -> EnhancementKind {
    let l = label.to_ascii_lowercase();
    if l.contains("widescreen") || l.contains("16:9") || l.contains("wide screen") {
        EnhancementKind::Widescreen
    } else if l.contains("fps")
        || l.contains("frame rate")
        || l.contains("framerate")
        || l.contains("60hz")
        || l.contains("50hz")
    {
        EnhancementKind::FrameRate
    } else {
        EnhancementKind::Other
    }
}

/// Plain words for a patch name; a name with nothing to improve is kept.
pub fn plain_title(label: &str) -> String {
    let l = label.trim();
    match l.to_ascii_lowercase().as_str() {
        "widescreen 16:9" | "widescreen" => "Widescreen (16:9)".to_string(),
        "60 fps" | "60fps" => "Smoother: 60 frames a second".to_string(),
        "30 fps" | "30fps" => "Steadier: 30 frames a second".to_string(),
        _ => l.to_string(),
    }
}

/// A warning to show with an enhancement of this kind, or none.
pub fn caution(kind: EnhancementKind) -> Option<&'static str> {
    match kind {
        EnhancementKind::FrameRate => Some(
            "A higher frame rate can change how fast the game runs and needs a faster computer. Try it on its own first.",
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_classified_and_put_in_plain_words() {
        assert_eq!(classify("Widescreen 16:9"), EnhancementKind::Widescreen);
        assert_eq!(classify("60 FPS"), EnhancementKind::FrameRate);
        assert_eq!(classify("No-Interlacing"), EnhancementKind::Other);
        assert_eq!(plain_title("Widescreen 16:9"), "Widescreen (16:9)");
        assert_eq!(plain_title("No-Interlacing"), "No-Interlacing");
        assert!(caution(EnhancementKind::FrameRate).is_some());
        assert!(caution(EnhancementKind::Widescreen).is_none());
    }

    #[test]
    fn only_an_exact_match_can_be_applied() {
        let item = Enhancement {
            id: "Widescreen 16:9".into(),
            title: plain_title("Widescreen 16:9"),
            details: None,
            kind: EnhancementKind::Widescreen,
            state: EnhancementState::Off,
            warning: None,
        };
        let mut list = EnhancementList {
            emulator: "pcsx2",
            source: "test".into(),
            confidence: Confidence::Exact,
            items: vec![item],
            notes: vec![],
        };
        assert!(list.can_apply());
        list.confidence = Confidence::Suggestion("another version".into());
        assert!(!list.can_apply());
    }
}
