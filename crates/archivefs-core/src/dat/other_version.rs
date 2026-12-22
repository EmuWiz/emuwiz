//! "You have version 1.4 of this game, the catalogue lists 1.5."
//!
//! WHDLoad packages are matched by the checksum of the whole package, so a
//! package of another version is in no catalogue. Its file name says which one
//! it is (`Pirates_v1.4_0552.lha`), as do the names in the catalogue. That
//! comparison is a hint from file names only: it is never an identity, never
//! saved, and never makes a game verified. Neither version is called better.
use super::catalogue_selection::{
    CatalogueInventoryInputs, EvidenceValue, list_installed_catalogues, resolve_catalogue,
};
use super::library_identity_summary::DatVerificationState;
use crate::Database;

/// What a package name of the form `Title_v1.4_0552.lha` says.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PackageName {
    /// Letters and digits only, lower case.
    title: String,
    version: String,
    /// Everything after the version: release number, region, language, disks.
    parts: Vec<String>,
}

impl PackageName {
    fn read(file_name: &str) -> Option<Self> {
        let (stem, extension) = file_name.rsplit_once('.')?;
        if !["lha", "lzx"].contains(&extension.to_ascii_lowercase().as_str()) {
            return None;
        }
        let (title, rest) = stem.match_indices("_v").find_map(|(at, mark)| {
            let rest = &stem[at + mark.len()..];
            rest.starts_with(|c: char| c.is_ascii_digit())
                .then_some((&stem[..at], rest))
        })?;
        let title: String = title
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        let mut rest = rest.split('_').map(str::to_ascii_lowercase);
        let version = rest.next()?;
        (!title.is_empty()).then(|| Self {
            title,
            version,
            parts: rest.filter(|part| !part.is_empty()).collect(),
        })
    }

    fn is_hack(&self) -> bool {
        self.parts.iter().any(|part| part == "hack")
    }

    /// How close another release of the same title is: a shared release number
    /// first, then the fewest differences in region, language and disks.
    fn closeness(&self, other: &Self) -> (bool, std::cmp::Reverse<usize>) {
        let number = |part: &&String| part.len() == 4 && part.bytes().all(|b| b.is_ascii_digit());
        let same_release = self
            .parts
            .iter()
            .filter(number)
            .any(|part| other.parts.contains(part));
        let only_in = |a: &Self, b: &Self| a.parts.iter().filter(|p| !b.parts.contains(p)).count();
        (
            same_release,
            std::cmp::Reverse(only_in(self, other) + only_in(other, self)),
        )
    }
}

/// Another release of the same game is in the catalogue, going by the names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherVersion {
    yours: String,
    /// The versions of the closest listed releases, as written there. Holds
    /// `yours` when the catalogue lists that version in another release.
    listed: Vec<String>,
}

impl OtherVersion {
    pub fn sentence(&self) -> String {
        if self.listed.contains(&self.yours) {
            return "Going by the file name, you likely have a different release of this game than \
                    the one in the catalogue. This is not confirmed."
                .into();
        }
        let listed = match self.listed.as_slice() {
            [one] => format!("version {one}"),
            [first @ .., last] => format!("versions {} and {last}", first.join(", ")),
            [] => unreachable!("only made with a listed version"),
        };
        format!(
            "Going by the file name, you likely have version {} of this game. The catalogue lists \
             {listed}. This is not confirmed.",
            self.yours
        )
    }

    /// What the person can do. Nothing has to be done.
    pub fn next_step(&self) -> &'static str {
        "You can keep the game as it is. A catalogue that lists your version, often an older one, \
         could confirm it."
    }
}

/// Looks for another release of the game called `file_name` among the file
/// names a catalogue lists. `None` when the name has no version, when the
/// catalogue has no game of exactly that title, or when it lists this very
/// name: then the version is not what differs.
pub fn other_version<'a>(
    file_name: &str,
    listed: impl IntoIterator<Item = &'a str>,
) -> Option<OtherVersion> {
    let yours = PackageName::read(file_name)?;
    let mut others = Vec::new();
    for name in listed {
        let Some(other) = PackageName::read(name).filter(|other| other.title == yours.title) else {
            continue;
        };
        if other == yours {
            return None;
        }
        if other.is_hack() == yours.is_hack() {
            others.push((yours.closeness(&other), other.version));
        }
    }
    let closest = others.iter().map(|(closeness, _)| *closeness).max()?;
    let mut listed: Vec<String> = others
        .into_iter()
        .filter(|(closeness, _)| *closeness == closest)
        .map(|(_, version)| version)
        .collect();
    listed.sort();
    listed.dedup();
    Some(OtherVersion {
        yours: yours.version,
        listed,
    })
}

/// [`other_version`] for one game of the library, in the catalogues in use for
/// its system. Only for a game that was checked and that nothing lists: before
/// a check nobody knows whether the catalogue has it. Reads catalogue files, so
/// for a worker; never a game file.
pub fn other_version_of_game(
    database: &Database,
    archive_id: i64,
    file_name: &str,
    platform: &str,
    inputs: CatalogueInventoryInputs<'_>,
) -> crate::Result<Option<OtherVersion>> {
    if PackageName::read(file_name).is_none() {
        return Ok(None);
    }
    let checks = database.library_dat_identities_for_item(archive_id)?;
    // Any entry that fits, even an uncertain one, says more than a file name.
    if checks.iter().any(|check| {
        !matches!(
            check.verification_state,
            DatVerificationState::NoMatch | DatVerificationState::NoUsableEvidence
        )
    }) {
        return Ok(None);
    }
    let checked = !checks.is_empty()
        || database
            .dat_recheck_attempts()?
            .iter()
            .any(|attempt| attempt.archive_id == archive_id);
    if !checked {
        return Ok(None);
    }
    let platform = crate::canonical_platform_for_alias(platform);
    let mut names = Vec::new();
    for row in list_installed_catalogues(inputs) {
        let (EvidenceValue::Assigned(system) | EvidenceValue::Confirmed(system)) = &row.platform
        else {
            continue;
        };
        if !row.enabled
            || platform.is_none()
            || crate::canonical_platform_for_alias(system) != platform
        {
            continue;
        }
        let Ok(catalogue) = resolve_catalogue(&row.reference, inputs) else {
            continue;
        };
        for game in catalogue.parsed.games {
            names.extend(game.roms.into_iter().map(|rom| rom.name));
        }
    }
    Ok(other_version(file_name, names.iter().map(String::as_str)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn versions(file_name: &str, listed: &[&str]) -> Option<Vec<String>> {
        other_version(file_name, listed.iter().copied()).map(|found| found.listed)
    }

    #[test]
    fn a_package_of_another_version_is_named_as_likely() {
        let found = other_version("Pirates_v1.4_0552.lha", ["Pirates_v1.5_0552.lha"]).unwrap();
        assert_eq!(
            found.sentence(),
            "Going by the file name, you likely have version 1.4 of this game. The catalogue lists \
             version 1.5. This is not confirmed."
        );
        assert!(
            found
                .next_step()
                .starts_with("You can keep the game as it is.")
        );
        // Neither direction is called better.
        let newer = other_version("Pirates_v1.5_0552.lha", ["Pirates_v1.4_0552.lha"]).unwrap();
        assert!(newer.sentence().contains("you likely have version 1.5"));
        assert_eq!(newer.next_step(), found.next_step());
    }

    #[test]
    fn the_same_release_number_is_the_best_comparison_and_a_hack_is_none() {
        assert_eq!(
            versions(
                "SuperHangOn_v1.5_0816.lha",
                &[
                    "SuperHangOn_v1.7a_0816.lha",
                    "SuperHangOn_v1.8_NTSC.lha",
                    "SuperHangOn_v1.5_Hack_by_Earok.lha",
                ]
            ),
            Some(vec!["1.7a".into()])
        );
        assert_eq!(
            versions(
                "SuperHangOn_v1.5_0816.lha",
                &["SuperHangOn_v1.5_Hack_by_Earok.lha"]
            ),
            None
        );
    }

    #[test]
    fn the_same_version_in_another_release_names_no_version() {
        let found = other_version(
            "OutRun_v1.2_Sega_2355.lha",
            ["OutRun_v1.2_1161.lha", "OutRun_v1.2_NTSC_2355.lha"],
        )
        .unwrap();
        let sentence = found.sentence();
        assert!(
            sentence.contains("a different release of this game"),
            "{sentence}"
        );
        assert!(!sentence.contains("1.2"), "{sentence}");
    }

    #[test]
    fn several_equally_close_versions_are_all_named() {
        let found = other_version(
            "Akira_v1.0.lha",
            ["Akira_v1.3.lha", "Akira_v1.2.lha", "Akira_v1.4_CD32.lha"],
        )
        .unwrap();
        assert!(found.sentence().contains("lists versions 1.2 and 1.3."));
    }

    #[test]
    fn names_that_say_nothing_give_no_hint() {
        let listed = [
            "Pirates_v1.5_0552.lha",
            "PiratesGold_v1.0.lha",
            "Turrican2_v1.1.lha",
        ];
        for name in [
            "Pirates.lha",
            "Pirates_final.lha",
            "Pirates_v1.4_0552.adf",
            "Cadaver_v2.2_0900.lha",
            // A longer or shorter title is another game.
            "PiratesGold2_v1.0.lha",
            "Turrican_v1.0.lha",
            // Listed under this very name: something else differs.
            "Pirates_v1.5_0552.lha",
            "",
            "_v1.0.lha",
            "É_v.lha",
        ] {
            assert_eq!(versions(name, &listed), None, "{name}");
        }
    }

    #[test]
    fn real_package_names() {
        for (yours, listed, expected) in [
            (
                "ArmyMoves_v1.2_2442.lha",
                &["ArmyMoves_v2.0.lha", "ArmyMoves_v2.0_CU_2442.lha"][..],
                "2.0",
            ),
            ("OneOnOne_v1.0.lha", &["OneOnOne_v1.1_NTSC_0907.lha"], "1.1"),
            (
                "20000LeaguesUnderTheSea_v0.4.lha",
                &[
                    "20000LeaguesUnderTheSea_v1.1.lha",
                    "20000LeaguesUnderTheSea_v1.1_Es.lha",
                ],
                "1.1",
            ),
            (
                "GhoulsNGhosts_v1.0_2252.lha",
                &[
                    "GhoulsNGhosts_v1.3_1Disk_1985.lha",
                    "GhoulsNGhosts_v1.3_2Disk_2252.lha",
                ],
                "1.3",
            ),
            (
                "InsectsInSpace_v1.1.lha",
                &["InsectsInSpace_v1.2_0829.lha"],
                "1.2",
            ),
            (
                "Stormball_v1.1_0404.lha",
                &["Stormball_v1.2_0404.lha"],
                "1.2",
            ),
        ] {
            assert_eq!(
                versions(yours, listed),
                Some(vec![expected.to_string()]),
                "{yours}"
            );
        }
    }
}
