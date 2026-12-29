//! What a Nintendo Switch file is (base game, update or DLC), read from the
//! title ID in its name.
//!
//! The kind is part of the ID: the lowest 13 bits are zero for a base game and
//! `0x800` for its update; anything else is add-on content. Reading the ID
//! from inside the file would need console keys, so a name without one says
//! nothing: it is never guessed to be a base game. This is a hint from the
//! name, not identification of the content.

use std::path::Path;

/// What a Switch file is, by the title ID in its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchKind {
    Base,
    Update,
    Dlc,
}

impl SwitchKind {
    /// The words shown for it.
    #[must_use]
    pub fn words(self) -> &'static str {
        match self {
            Self::Base => "Base game (from the title ID in its name)",
            Self::Update => "Update (from the title ID in its name)",
            Self::Dlc => "DLC (from the title ID in its name)",
        }
    }
}

/// Shown for a Switch file whose name carries no title ID.
pub const KIND_NOT_KNOWN: &str = "Kind not known from the name";

/// Whether `platform` (an ID or any name of it) is the Nintendo Switch.
#[must_use]
pub fn is_switch(platform: &str) -> bool {
    crate::canonical_platform_for_alias(platform) == Some("Switch")
}

/// The texts in square brackets in `name`, in order, without the brackets.
fn tags(name: &str) -> impl Iterator<Item = &str> {
    name.split('[')
        .skip(1)
        .filter_map(|rest| rest.split_once(']').map(|(tag, _)| tag))
}

/// Whether `tag` is a Switch title ID: 16 hexadecimal digits, application
/// range (`01...`).
fn title_id(tag: &str) -> Option<u64> {
    (tag.len() == 16 && tag.starts_with("01") && tag.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u64::from_str_radix(tag, 16).ok())
        .flatten()
}

fn is_version(tag: &str) -> bool {
    tag.strip_prefix(['v', 'V'])
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The one title ID `name` states. `None` without one, or with two that differ.
#[must_use]
pub fn title_id_in_name(name: &str) -> Option<u64> {
    let mut ids = tags(name).filter_map(title_id);
    let id = ids.next()?;
    ids.all(|other| other == id).then_some(id)
}

/// The title ID a file's name states, for a file of the Switch.
#[must_use]
pub fn title_id_of(path: &Path, platform: Option<&str>) -> Option<u64> {
    if !platform.is_some_and(is_switch) {
        return None;
    }
    title_id_in_name(&path.file_name()?.to_string_lossy())
}

/// The kind `name` states. `None` without a title ID, or with two that differ.
#[must_use]
pub fn kind_in_name(name: &str) -> Option<SwitchKind> {
    Some(match title_id_in_name(name)? & 0x1FFF {
        0 => SwitchKind::Base,
        0x800 => SwitchKind::Update,
        _ => SwitchKind::Dlc,
    })
}

/// Whether a listed file counts as a game of its own. False only for a Switch
/// file whose name carries one clear title ID that marks an update or DLC; a
/// file whose kind is not known counts. From the names alone: no file and no
/// database is read.
#[must_use]
pub fn counts_as_a_game(path: &Path, platform: Option<&str>) -> bool {
    title_id_of(path, platform).is_none_or(|id| id & 0x1FFF == 0)
}

/// The kind words for a game's row, `None` for a game of another system.
#[must_use]
pub fn kind_words(path: &Path, platform: &str) -> Option<&'static str> {
    if !is_switch(platform) {
        return None;
    }
    let name = path.file_name()?.to_string_lossy();
    Some(kind_in_name(&name).map_or(KIND_NOT_KNOWN, SwitchKind::words))
}

/// `new`, the name a rule makes for the file named `old`, with the title ID and
/// version of an update or DLC put back when the rule dropped the ID: without
/// it the file would look like the base game.
#[must_use]
pub fn keep_kind(old: &str, new: String) -> String {
    let kind = kind_in_name(old);
    if !matches!(kind, Some(SwitchKind::Update | SwitchKind::Dlc)) || kind_in_name(&new) == kind {
        return new;
    }
    let mut kept = new.trim_end().to_owned();
    let mut id_kept = false;
    for tag in tags(old) {
        let is_id = title_id(tag).is_some();
        if (is_id && !id_kept) || (is_version(tag) && !tags(&new).any(is_version)) {
            id_kept |= is_id;
            kept.push_str(&format!(" [{tag}]"));
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "Made Up Game [0100AAAAAAAA8000][US][v0]";
    const UPDATE: &str = "Made Up Game [0100AAAAAAAA8800][US][v65536]";
    const DLC: &str = "Made Up Game [0100aaaaaaaa9001][v0]";

    #[test]
    fn the_title_id_tells_base_update_and_dlc_apart() {
        assert_eq!(kind_in_name(BASE), Some(SwitchKind::Base));
        assert_eq!(kind_in_name(UPDATE), Some(SwitchKind::Update));
        assert_eq!(kind_in_name(DLC), Some(SwitchKind::Dlc));
        // The digit above the last three is part of it.
        assert_eq!(
            kind_in_name("Made Up Game [0100AAAAAAAA9000]"),
            Some(SwitchKind::Dlc)
        );
    }

    #[test]
    fn a_name_without_one_clear_title_id_is_never_guessed() {
        for name in [
            "Made Up Game",
            "Made Up Game Update v1.2",
            "Made Up Game [v0][Base]",
            "Made Up Game [0100AAAAAAAA800]",
            "Made Up Game [FF00AAAAAAAA8000]",
            "Made Up Game [0100AAAAAAAA8000][0100AAAAAAAA8800]",
        ] {
            assert_eq!(kind_in_name(name), None, "{name}");
        }
        let path = Path::new("/games/switch/Made Up Game.nsp");
        assert_eq!(kind_words(path, "Switch"), Some(KIND_NOT_KNOWN));
        assert_eq!(kind_words(path, "PS4"), None);
    }

    #[test]
    fn only_a_marked_update_or_dlc_is_not_a_game_of_its_own() {
        let counts = |name: &str, platform| {
            counts_as_a_game(&Path::new("/games").join(format!("{name}.nsp")), platform)
        };
        assert!(counts(BASE, Some("Switch")));
        assert!(!counts(UPDATE, Some("Switch")));
        assert!(!counts(DLC, Some("Switch")));
        assert!(counts("Made Up Game", Some("Switch")), "kind not known");
        assert!(counts(UPDATE, Some("PS4")) && counts(UPDATE, None));
    }

    #[test]
    fn a_rule_never_makes_an_update_or_dlc_look_like_the_base_game() {
        let new = || "Made Up Game".to_owned();
        assert_eq!(
            keep_kind(UPDATE, new()),
            "Made Up Game [0100AAAAAAAA8800] [v65536]"
        );
        assert_eq!(
            keep_kind(DLC, new()),
            "Made Up Game [0100aaaaaaaa9001] [v0]"
        );
        // A base game may lose its ID, and a name that kept its own is left.
        assert_eq!(keep_kind(BASE, new()), "Made Up Game");
        let tidy = "Made Up Game [0100AAAAAAAA8800][v65536]";
        assert_eq!(keep_kind(UPDATE, tidy.to_owned()), tidy);
        assert_eq!(keep_kind("Made Up Game", new()), "Made Up Game");
    }
}
