//! libretro thumbnails: box art, in-game snaps, title screens and logos.
//!
//! The thumbnail server is keyed by system folder and by the catalogue
//! (No-Intro / Redump) game name, so a verified catalogue name on a known
//! platform is an exact key and needs no search and no account. A game that
//! is not verified is offered the same files as a suggestion only.
//!
//! The lookup itself makes no request: it builds the addresses. Whether a
//! file exists is learned when it is downloaded; a missing file leaves that
//! kind of artwork to the next provider.

use super::super::assets::approved_hosts;
use super::super::evidence::MatchBasis;
use super::super::provider::{
    AssetReference, Capabilities, ProviderCandidate, ScrapeOutcome, ScrapeProvider, ScrapeQuery,
};
use crate::metadata_aggregation::{AssetKind, Provider};

/// Canonical EmuWiz platform id -> thumbnail system folder.
const SYSTEMS: &[(&str, &str)] = &[
    ("NES", "Nintendo - Nintendo Entertainment System"),
    ("SNES", "Nintendo - Super Nintendo Entertainment System"),
    ("N64", "Nintendo - Nintendo 64"),
    ("Game Boy", "Nintendo - Game Boy"),
    ("Game Boy Color", "Nintendo - Game Boy Color"),
    ("Game Boy Advance", "Nintendo - Game Boy Advance"),
    ("Nintendo DS", "Nintendo - Nintendo DS"),
    ("Nintendo 3DS", "Nintendo - Nintendo 3DS"),
    ("GameCube", "Nintendo - GameCube"),
    ("Wii", "Nintendo - Wii"),
    ("WiiU", "Nintendo - Wii U"),
    ("Virtual Boy", "Nintendo - Virtual Boy"),
    ("Pokemon Mini", "Nintendo - Pokemon Mini"),
    ("MegaDrive", "Sega - Mega Drive - Genesis"),
    ("MasterSystem", "Sega - Master System - Mark III"),
    ("GameGear", "Sega - Game Gear"),
    ("Sega 32X", "Sega - 32X"),
    ("Sega CD", "Sega - Mega-CD - Sega CD"),
    ("Saturn", "Sega - Saturn"),
    ("Dreamcast", "Sega - Dreamcast"),
    ("Sega Pico", "Sega - PICO"),
    ("PSX", "Sony - PlayStation"),
    ("PS2", "Sony - PlayStation 2"),
    ("PS3", "Sony - PlayStation 3"),
    ("PSP", "Sony - PlayStation Portable"),
    ("PlayStation Vita", "Sony - PlayStation Vita"),
    ("PC Engine", "NEC - PC Engine - TurboGrafx 16"),
    ("TurboGrafx-16", "NEC - PC Engine - TurboGrafx 16"),
    ("PC Engine CD", "NEC - PC Engine CD - TurboGrafx-CD"),
    ("PC-FX", "NEC - PC-FX"),
    ("Atari2600", "Atari - 2600"),
    ("Atari5200", "Atari - 5200"),
    ("Atari7800", "Atari - 7800"),
    ("Atari Jaguar", "Atari - Jaguar"),
    ("Atari Lynx", "Atari - Lynx"),
    ("AtariST", "Atari - ST"),
    ("ColecoVision", "Coleco - ColecoVision"),
    ("Intellivision", "Mattel - Intellivision"),
    ("Vectrex", "GCE - Vectrex"),
    ("Neo Geo Pocket", "SNK - Neo Geo Pocket"),
    ("Neo Geo Pocket Color", "SNK - Neo Geo Pocket Color"),
    ("Neo Geo CD", "SNK - Neo Geo CD"),
    ("WonderSwan", "Bandai - WonderSwan"),
    ("WonderSwan Color", "Bandai - WonderSwan Color"),
    ("3DO", "The 3DO Company - 3DO"),
    ("MSX", "Microsoft - MSX"),
    ("MSX2", "Microsoft - MSX2"),
    ("Xbox", "Microsoft - Xbox"),
    ("Commodore 64", "Commodore - 64"),
    ("Amiga", "Commodore - Amiga"),
    ("ZX Spectrum", "Sinclair - ZX Spectrum"),
    ("Amstrad CPC", "Amstrad - CPC"),
    ("Watara Supervision", "Watara - Supervision"),
    ("Videopac", "Magnavox - Odyssey2"),
    ("Philips CD-i", "Philips - CD-i"),
];

/// Artwork kind -> thumbnail folder, on the server and in the front end's
/// own local thumbnail folders alike.
pub(crate) const KINDS: &[(AssetKind, &str)] = &[
    (AssetKind::CoverFront, "Named_Boxarts"),
    (AssetKind::Screenshot, "Named_Snaps"),
    (AssetKind::TitleScreen, "Named_Titles"),
    (AssetKind::Logo, "Named_Logos"),
];

const OFFERED: &[AssetKind] = &[
    AssetKind::CoverFront,
    AssetKind::Screenshot,
    AssetKind::TitleScreen,
    AssetKind::Logo,
];

pub fn system_folder(platform: &str) -> Option<&'static str> {
    SYSTEMS
        .iter()
        .find(|(id, _)| *id == platform)
        .map(|(_, folder)| *folder)
}

/// The thumbnail file name for a catalogue name: the characters RetroArch
/// cannot keep in a file name become `_`.
pub fn thumbnail_name(game_name: &str) -> String {
    game_name
        .chars()
        .map(|character| match character {
            '&' | '*' | '/' | ':' | '`' | '<' | '>' | '?' | '\\' | '|' | '"' => '_',
            other => other,
        })
        .collect()
}

fn address(system: &str, folder: &str, name: &str) -> Option<String> {
    let host = approved_hosts(Provider::LibretroThumbnails).first()?;
    let mut url = url::Url::parse(&format!("https://{host}/")).ok()?;
    url.path_segments_mut()
        .ok()?
        .push(system)
        .push(folder)
        .push(&format!("{name}.png"));
    Some(url.into())
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LibretroThumbnails;

impl ScrapeProvider for LibretroThumbnails {
    fn id(&self) -> Provider {
        Provider::LibretroThumbnails
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            fields: &[],
            assets: OFFERED,
            provider_ids: false,
        }
    }

    fn lookup(&self, query: &ScrapeQuery<'_>, _now_unix_seconds: u64) -> ScrapeOutcome {
        let evidence = query.evidence;
        let Some(system) = evidence.lookup_platform().and_then(system_folder) else {
            return ScrapeOutcome::NotApplicable {
                detail: "libretro thumbnails has no folder for this platform".to_string(),
            };
        };
        let Some(name) = evidence
            .verified
            .as_ref()
            .map(|verified| verified.name.as_str())
            .or(evidence.sendable_hint())
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            return ScrapeOutcome::NotApplicable {
                detail: "the game has no name to look up".to_string(),
            };
        };
        let name = thumbnail_name(name);
        let assets = KINDS
            .iter()
            .filter_map(|(kind, folder)| {
                address(system, folder, &name).map(|url| AssetReference {
                    kind: *kind,
                    url,
                    region: None,
                })
            })
            .collect();
        ScrapeOutcome::Found(vec![ProviderCandidate {
            provider_game_id: Some(format!("{system}/{name}")),
            // No title of its own: the name is ours, so there is nothing to
            // compare against the catalogue.
            title: None,
            platform: evidence.lookup_platform().map(str::to_string),
            basis: Some(MatchBasis::VerifiedNamePlatform),
            assets,
            ..Default::default()
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::evidence::{GameEvidence, GameKey, VerifiedName};
    use super::super::super::http::approved_https_url;
    use super::*;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn lookup(evidence: &GameEvidence) -> ScrapeOutcome {
        LibretroThumbnails.lookup(
            &ScrapeQuery {
                evidence,
                provider_ids: &BTreeMap::new(),
                want_fields: &[],
                want_assets: OFFERED,
            },
            0,
        )
    }

    fn evidence(
        platform: Option<&str>,
        verified: Option<&str>,
        hint: Option<&str>,
    ) -> GameEvidence {
        let mut evidence = GameEvidence::new(GameKey::from_path(Path::new("/games/a")));
        evidence.platform = platform.map(str::to_string);
        evidence.verified = verified.map(|name| VerifiedName {
            name: name.to_string(),
            source: "No-Intro".to_string(),
        });
        evidence.title_hint = hint.map(str::to_string);
        evidence.send_unverified_name = true;
        evidence
    }

    #[test]
    fn a_file_name_is_not_put_in_an_address_unless_the_caller_allows_it() {
        let mut unverified = evidence(Some("SNES"), None, Some("My Private Dump v3"));
        unverified.send_unverified_name = false;
        assert!(matches!(
            lookup(&unverified),
            ScrapeOutcome::NotApplicable { .. }
        ));
    }

    #[test]
    fn a_verified_name_becomes_exact_addresses_on_the_approved_host() {
        let ScrapeOutcome::Found(candidates) = lookup(&evidence(
            Some("SNES"),
            Some("Legend of Zelda, The - A Link to the Past (USA)"),
            None,
        )) else {
            panic!("expected a candidate");
        };
        let candidate = &candidates[0];
        assert_eq!(candidate.basis, Some(MatchBasis::VerifiedNamePlatform));
        assert_eq!(candidate.assets.len(), 4);
        assert_eq!(
            candidate.assets[0].url,
            "https://thumbnails.libretro.com/Nintendo%20-%20Super%20Nintendo%20Entertainment%20System/Named_Boxarts/Legend%20of%20Zelda,%20The%20-%20A%20Link%20to%20the%20Past%20(USA).png"
        );
        for asset in &candidate.assets {
            approved_https_url(&asset.url, approved_hosts(Provider::LibretroThumbnails)).unwrap();
        }
    }

    #[test]
    fn characters_retroarch_replaces_are_replaced_and_a_name_cannot_leave_its_folder() {
        assert_eq!(
            thumbnail_name("Sonic & Knuckles: What? (USA)"),
            "Sonic _ Knuckles_ What_ (USA)"
        );
        let ScrapeOutcome::Found(candidates) =
            lookup(&evidence(Some("SNES"), Some("../../etc/passwd"), None))
        else {
            panic!("expected a candidate");
        };
        let url = url::Url::parse(&candidates[0].assets[0].url).unwrap();
        assert_eq!(url.path_segments().unwrap().count(), 3);
        assert!(url.path().ends_with("/Named_Boxarts/.._.._etc_passwd.png"));
    }

    #[test]
    fn an_unknown_platform_or_a_nameless_game_is_not_applicable() {
        assert!(matches!(
            lookup(&evidence(Some("ScummVM"), Some("Game"), None)),
            ScrapeOutcome::NotApplicable { .. }
        ));
        assert!(matches!(
            lookup(&evidence(None, Some("Game"), None)),
            ScrapeOutcome::NotApplicable { .. }
        ));
        assert!(matches!(
            lookup(&evidence(Some("SNES"), None, None)),
            ScrapeOutcome::NotApplicable { .. }
        ));
    }

    #[test]
    fn every_mapped_platform_is_a_canonical_platform_id() {
        for (platform, _) in SYSTEMS {
            assert!(
                crate::platform::platform_by_id(platform).is_some(),
                "{platform} is not a canonical platform id"
            );
        }
    }

    #[test]
    fn an_unverified_game_gets_the_files_as_a_suggestion_only() {
        use super::super::super::evidence::{CandidateIdentity, MatchDecision, decide};
        let game = evidence(Some("SNES"), None, Some("Super Mario World (USA)"));
        let ScrapeOutcome::Found(candidates) = lookup(&game) else {
            panic!("expected a candidate");
        };
        let decision = decide(
            &game,
            &CandidateIdentity {
                title: None,
                platform: candidates[0].platform.as_deref(),
                basis: candidates[0].basis.unwrap(),
            },
        );
        assert!(matches!(decision, MatchDecision::Suggestion { .. }));
    }
}
