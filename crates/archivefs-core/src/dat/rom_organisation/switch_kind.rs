//! What a Nintendo Switch or Wii U file is (base game, update or DLC), read
//! from the title ID in its name.
//!
//! The kind is part of the ID. Switch: the lowest 13 bits are zero for a base
//! game and `0x800` for its update; anything else is add-on content. Wii U:
//! the first eight digits are `00050000` for a game, `0005000E` for an update
//! and `0005000C` for DLC, and the last eight are the same for all three.
//! A Switch package (`.nsp`) can also state its ID in its own unencrypted file
//! table ([`super::switch_contents`]); any other file would need console keys.
//! Where neither says anything it is never guessed to be a base game, and where
//! the name and the file disagree neither is believed. This is a hint, not
//! identification of the content.

use std::path::Path;

/// What a Switch or Wii U file is, by its title ID.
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

    fn plain(self) -> &'static str {
        match self {
            Self::Base => "Base game",
            Self::Update => "Update",
            Self::Dlc => "DLC",
        }
    }
}

/// What is said about a file's title ID, by its name and by the file itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stated {
    Nothing,
    /// The name says so; the file says the same or nothing.
    ByName(u64),
    /// Only the file's own contents say so.
    ByContents(u64),
    Disagree {
        name: u64,
        contents: u64,
    },
}

/// Shown for a Switch file whose name carries no title ID.
pub const KIND_NOT_KNOWN: &str = "Kind not known from the name";

/// Whether `platform` (an ID or any name of it) is the Nintendo Switch.
#[must_use]
pub fn is_switch(platform: &str) -> bool {
    crate::canonical_platform_for_alias(platform) == Some("Switch")
}

/// Whether `platform` (an ID or any name of it) is the Wii U.
#[must_use]
pub fn is_wii_u(platform: &str) -> bool {
    crate::canonical_platform_for_alias(platform) == Some("WiiU")
}

/// The first eight digits of a Wii U game, update and DLC.
const WII_U: [(u32, SwitchKind); 3] = [
    (0x0005_0000, SwitchKind::Base),
    (0x0005_000E, SwitchKind::Update),
    (0x0005_000C, SwitchKind::Dlc),
];

/// The kind a title ID states. The two systems' IDs never overlap.
pub(super) fn kind_of_id(id: u64) -> Option<SwitchKind> {
    if id >> 56 == 1 {
        return Some(match id & 0x1FFF {
            0 => SwitchKind::Base,
            0x800 => SwitchKind::Update,
            _ => SwitchKind::Dlc,
        });
    }
    WII_U
        .iter()
        .find(|(high, _)| u64::from(*high) == id >> 32)
        .map(|(_, kind)| *kind)
}

/// The texts in square brackets in `name`, in order, without the brackets.
fn tags(name: &str) -> impl Iterator<Item = &str> {
    name.split('[')
        .skip(1)
        .filter_map(|rest| rest.split_once(']').map(|(tag, _)| tag))
}

/// The title ID `tag` is: 16 hexadecimal digits, a Switch application
/// (`01...`) or a Wii U game, update or DLC.
fn title_id(tag: &str) -> Option<u64> {
    (tag.len() == 16 && tag.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u64::from_str_radix(tag, 16).ok())
        .flatten()
        .filter(|id| kind_of_id(*id).is_some())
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

/// The name that can state a file's title ID: its own, or for the program of
/// an unpacked Wii U title (`Title [ID]/code/x.rpx`) its folder's.
fn naming(path: &Path) -> Option<&std::ffi::OsStr> {
    let program = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rpx"));
    match path.parent() {
        Some(code) if program && code.file_name().is_some_and(|name| name == "code") => {
            code.parent()?.file_name()
        }
        _ => path.file_name(),
    }
}

fn stated(path: &Path, platform: &str) -> Stated {
    let (switch, wii_u) = (is_switch(platform), is_wii_u(platform));
    if !switch && !wii_u {
        return Stated::Nothing;
    }
    let name = naming(path)
        .and_then(|name| title_id_in_name(&name.to_string_lossy()))
        .filter(|id| (id >> 56 == 1) == switch);
    let contents = switch
        .then(|| super::switch_contents::id_in_contents(path))
        .flatten();
    match (name, contents) {
        (None, None) => Stated::Nothing,
        (None, Some(id)) => Stated::ByContents(id),
        (Some(name), Some(contents)) if name != contents => Stated::Disagree { name, contents },
        (Some(id), _) => Stated::ByName(id),
    }
}

/// The title ID of a file of the Switch or the Wii U, by its name or its own
/// contents. `None` when neither states one, or when they disagree.
#[must_use]
pub fn title_id_of(path: &Path, platform: Option<&str>) -> Option<u64> {
    match stated(path, platform?) {
        Stated::ByName(id) | Stated::ByContents(id) => Some(id),
        Stated::Nothing | Stated::Disagree { .. } => None,
    }
}

/// The kind a file of `platform` states.
#[must_use]
pub fn kind_of(path: &Path, platform: Option<&str>) -> Option<SwitchKind> {
    title_id_of(path, platform).and_then(kind_of_id)
}

/// For a Wii U file whose name states its title ID: its kind, and the half of
/// the ID a game shares with its updates and DLC.
#[must_use]
pub fn wii_u_title(path: &Path, platform: &str) -> Option<(SwitchKind, u32)> {
    if !is_wii_u(platform) {
        return None;
    }
    let id = title_id_of(path, Some(platform))?;
    Some((kind_of_id(id)?, id as u32))
}

/// The kind `name` states. `None` without a title ID, or with two that differ.
#[must_use]
pub fn kind_in_name(name: &str) -> Option<SwitchKind> {
    kind_of_id(title_id_in_name(name)?)
}

/// Whether a listed file counts as a game of its own. False only for a Switch
/// or Wii U file with one clear title ID that marks an update or DLC; a file
/// whose kind is not known counts. No file and no database is read here.
#[must_use]
pub fn counts_as_a_game(path: &Path, platform: Option<&str>) -> bool {
    !matches!(
        kind_of(path, platform),
        Some(SwitchKind::Update | SwitchKind::Dlc)
    )
}

/// The kind words for a game's row, `None` for a game of another system.
#[must_use]
pub fn kind_words(path: &Path, platform: &str) -> Option<String> {
    let said = |id| kind_of_id(id).map_or("Kind not known", SwitchKind::plain);
    match stated(path, platform) {
        Stated::ByName(id) => kind_of_id(id).map(|kind| kind.words().to_owned()),
        Stated::ByContents(id) => Some(format!("{} (from the file's own contents)", said(id))),
        Stated::Disagree { name, contents } => Some(format!(
            "Its name and its contents disagree. Name: {} [{name:016X}]. \
             The file's own contents: {} [{contents:016X}]",
            said(name),
            said(contents)
        )),
        Stated::Nothing => is_switch(platform).then(|| KIND_NOT_KNOWN.to_owned()),
    }
}

/// [`kind_words`] when the file's own contents say something its name does not.
#[must_use]
pub fn words_from_contents(path: &Path, platform: &str) -> Option<String> {
    matches!(
        stated(path, platform),
        Stated::ByContents(_) | Stated::Disagree { .. }
    )
    .then(|| kind_words(path, platform))
    .flatten()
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
    use std::path::PathBuf;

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
        assert_eq!(kind_words(path, "Switch").as_deref(), Some(KIND_NOT_KNOWN));
        assert_eq!(kind_words(path, "PS4"), None);
    }

    #[test]
    fn a_package_without_an_id_in_its_name_is_what_its_contents_say() {
        let path = Path::new("/known-by-contents/Made Up Game v1.4.nsp");
        assert!(counts_as_a_game(path, Some("Switch")));
        super::super::switch_contents::know_for_test(path, 0x0100_AAAA_AAAA_8800);
        assert_eq!(
            title_id_of(path, Some("Switch")),
            Some(0x0100_AAAA_AAAA_8800)
        );
        assert_eq!(kind_of(path, Some("Switch")), Some(SwitchKind::Update));
        assert!(!counts_as_a_game(path, Some("Switch")));
        let words = "Update (from the file's own contents)";
        assert_eq!(kind_words(path, "Switch").as_deref(), Some(words));
        assert_eq!(words_from_contents(path, "Switch").as_deref(), Some(words));
        // Listed under another system, it says nothing.
        assert!(counts_as_a_game(path, Some("PS4")) && kind_words(path, "PS4").is_none());
    }

    #[test]
    fn a_name_and_contents_that_disagree_are_both_shown_and_neither_is_believed() {
        let path = PathBuf::from(format!("/known-by-contents/{UPDATE}.nsp"));
        super::super::switch_contents::know_for_test(&path, 0x0100_AAAA_AAAA_8800);
        assert_eq!(kind_of(&path, Some("Switch")), Some(SwitchKind::Update));
        assert_eq!(words_from_contents(&path, "Switch"), None, "both agree");

        let path = PathBuf::from(format!("/known-by-contents/{BASE}.nsp"));
        super::super::switch_contents::know_for_test(&path, 0x0100_AAAA_AAAA_8800);
        assert_eq!(title_id_of(&path, Some("Switch")), None);
        assert_eq!(kind_of(&path, Some("Switch")), None);
        assert!(
            counts_as_a_game(&path, Some("Switch")),
            "nothing is decided"
        );
        let words = words_from_contents(&path, "Switch").unwrap();
        for said in ["Base game [0100AAAAAAAA8000]", "Update [0100AAAAAAAA8800]"] {
            assert!(words.contains(said), "{words}");
        }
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

    #[test]
    fn a_wii_u_title_id_tells_a_game_its_update_and_its_dlc_apart() {
        let of = |name: &str| wii_u_title(Path::new(name), "WiiU");
        let half = 0x1011_AA00;
        let base = "/g/Made Up Game [000500001011AA00].7z";
        let update = "/g/Made Up Game [0005000E1011AA00] [UPDATE v16].7z";
        let dlc = "/g/Made Up Game [0005000c1011aa00] [DLC].7z";
        assert_eq!(of(base), Some((SwitchKind::Base, half)));
        assert_eq!(of(update), Some((SwitchKind::Update, half)));
        assert_eq!(of(dlc), Some((SwitchKind::Dlc, half)));
        assert_eq!(
            of("/g/Made Up Game [000500001011AA00]/code/game.rpx"),
            Some((SwitchKind::Base, half))
        );
        // Another kind of title, no ID, or another system says nothing.
        assert_eq!(of("/g/Made Up Demo [000500021011AA00].7z"), None);
        assert_eq!(of("/g/Made Up Game (UPDATE).7z"), None);
        assert_eq!(wii_u_title(Path::new(update), "Wii"), None);
        assert_eq!(title_id_of(Path::new(update), Some("Switch")), None);
        let counts = |name: &str| counts_as_a_game(Path::new(name), Some("WiiU"));
        assert!(counts(base) && counts("/g/Made Up Game (UPDATE).7z"));
        assert!(!counts(update) && !counts(dlc));
        assert_eq!(
            keep_kind(
                "Made Up Game [0005000E1011AA00] [UPDATE v16]",
                "Made Up Game".into()
            ),
            "Made Up Game [0005000E1011AA00]"
        );
    }
}
