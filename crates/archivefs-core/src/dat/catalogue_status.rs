//! One plain status per catalogue, and why a download failed, for the DAT
//! Catalogues page. Pure functions over facts the page already has, so the
//! wording and the sandbox-versus-network distinction are tested once.

/// Where a catalogue stands, in the words a person uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogueHealth {
    /// Not on this computer.
    Missing,
    /// On this computer; whether it is the latest has not been checked.
    Installed,
    /// A newer version exists.
    Outdated,
    /// On this computer and the latest version.
    Healthy,
    /// Could not be checked or used right now.
    Unavailable,
}

impl CatalogueHealth {
    pub fn label(self) -> &'static str {
        match self {
            Self::Missing => "Missing",
            Self::Installed => "Installed",
            Self::Outdated => "Outdated",
            Self::Healthy => "Healthy",
            Self::Unavailable => "Unavailable",
        }
    }
}

/// Why a download or version check failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureCause {
    /// This copy of EmuWiz is a preview running in a sandbox with no network.
    /// Nothing is wrong with the catalogue or the connection.
    SandboxNoNetwork,
    /// The computer cannot reach the provider.
    NoNetwork,
    /// The provider asked EmuWiz to slow down.
    RateLimited,
    /// The provider refused or does not allow automatic downloads.
    ProviderRefused,
    /// The downloaded file did not pass EmuWiz's checks.
    FailedChecks,
    Other,
}

impl FailureCause {
    pub fn plain(self) -> &'static str {
        match self {
            Self::SandboxNoNetwork => {
                "This preview runs in a sandbox with no internet, so nothing could be downloaded. This is not a problem with the catalogue or your connection."
            }
            Self::NoNetwork => {
                "EmuWiz could not reach the provider. Check your internet connection and try again."
            }
            Self::RateLimited => {
                "The provider asked EmuWiz to wait. It will work if you try again later."
            }
            Self::ProviderRefused => {
                "The provider does not allow EmuWiz to download this automatically. Download it yourself and import the file."
            }
            Self::FailedChecks => {
                "The downloaded file did not pass EmuWiz's safety checks, so it was not installed. Your current catalogue is unchanged."
            }
            Self::Other => "The download did not work. Details are under Advanced.",
        }
    }

    /// The button the person should be offered.
    pub fn action(self) -> &'static str {
        match self {
            Self::SandboxNoNetwork => "Import a catalogue file",
            Self::NoNetwork | Self::RateLimited | Self::Other => "Try again",
            Self::ProviderRefused => "Import a catalogue file",
            Self::FailedChecks => "Try again",
        }
    }
}

/// Tells the causes apart from the failure's own words. `sandboxed` comes
/// from [`crate::confirmed_folders::in_sandbox`]: in a sandbox every network
/// failure reads as the sandbox, since the person cannot fix it there.
pub fn classify_failure(detail: &str, sandboxed: bool) -> FailureCause {
    let text = detail.to_ascii_lowercase();
    let network = [
        "offline",
        "dns",
        "connect",
        "network",
        "unreachable",
        "timed out",
        "timeout",
    ]
    .iter()
    .any(|word| text.contains(word));
    if sandboxed && network {
        FailureCause::SandboxNoNetwork
    } else if text.contains("rate limit") || text.contains("429") || text.contains("retry after") {
        FailureCause::RateLimited
    } else if text.contains("not permitted")
        || text.contains("does not allow")
        || text.contains("403")
        || text.contains("forbidden")
    {
        FailureCause::ProviderRefused
    } else if text.contains("checksum")
        || text.contains("hash")
        || text.contains("validation")
        || text.contains("not a dat")
    {
        FailureCause::FailedChecks
    } else if network {
        FailureCause::NoNetwork
    } else {
        FailureCause::Other
    }
}

/// What the page shows for one catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusLine {
    pub health: CatalogueHealth,
    pub plain: String,
    /// The button to offer, if any action helps.
    pub action: Option<&'static str>,
}

/// The one status for a catalogue. `failed` is the last failure's words.
pub fn status_line(
    installed: bool,
    update_available: bool,
    checked: bool,
    failed: Option<&str>,
    sandboxed: bool,
) -> StatusLine {
    if let Some(detail) = failed {
        let cause = classify_failure(detail, sandboxed);
        return StatusLine {
            health: CatalogueHealth::Unavailable,
            plain: cause.plain().to_owned(),
            action: Some(cause.action()),
        };
    }
    match (installed, update_available, checked) {
        (false, _, _) => StatusLine {
            health: CatalogueHealth::Missing,
            plain: "Not on this computer yet.".into(),
            action: Some("Download"),
        },
        (true, true, _) => StatusLine {
            health: CatalogueHealth::Outdated,
            plain: "A newer version is available.".into(),
            action: Some("Update"),
        },
        (true, false, true) => StatusLine {
            health: CatalogueHealth::Healthy,
            plain: "This is the latest version.".into(),
            action: None,
        },
        (true, false, false) => StatusLine {
            health: CatalogueHealth::Installed,
            plain: "On this computer. EmuWiz has not checked for a newer version yet.".into(),
            action: Some("Check for updates"),
        },
    }
}

/// Explains the two numbers people mix up: the version being the latest says
/// nothing about how many systems the catalogue has been read for.
pub fn coverage_note(latest: bool, systems_read: usize) -> Option<String> {
    (latest && systems_read == 0).then(|| {
        "This is the latest version, but EmuWiz has not read it for any system yet. The version check and the systems covered are separate: games are only checked against systems whose catalogue has been read.".to_owned()
    })
}

/// A family of catalogues that share one way of being updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Family {
    NoIntro,
    Tosec,
    RedumpBios,
    RedumpGames,
    MameLists,
    Fbneo,
}

/// How a family is kept up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateWay {
    /// EmuWiz downloads and installs it itself.
    Automatic,
    /// Automatic, but not set up on this computer yet; one click sets it up.
    AutomaticNotSetUp,
    /// The provider offers no way for EmuWiz to fetch it: download a pack in
    /// a browser, then import it.
    ImportPack,
    /// You supply the file yourself (a local file, or the provider forbids
    /// automatic downloads).
    SuppliedByYou,
}

/// What the person can press for a family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FamilyAction {
    /// Set the automatic family up now.
    SetUp,
    /// Open the provider's download page in the browser.
    OpenProviderPage(&'static str),
    /// Pick the downloaded file to import.
    ChoosePack,
}

/// Facts the page already has about one family.
#[derive(Debug, Clone, Copy)]
pub struct FamilyFacts {
    pub family: Family,
    /// Set up to update by itself (configured), for the automatic families.
    pub set_up: bool,
    /// How many catalogues of this family are on this computer.
    pub installed: usize,
}

/// One plain line per family: what it is, how it updates, and the next step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FamilyStatus {
    pub family: Family,
    pub name: &'static str,
    pub way: UpdateWay,
    pub plain: String,
    /// The provider's own rule, in plain words, when it is the reason.
    pub provider_note: Option<&'static str>,
    pub actions: Vec<FamilyAction>,
}

const NO_INTRO_PAGE: &str = "https://datomatic.no-intro.org/";
const TOSEC_PAGE: &str = "https://www.tosecdev.org/downloads";

/// The one status for a family.
pub fn family_status(facts: FamilyFacts) -> FamilyStatus {
    let FamilyFacts {
        family,
        set_up,
        installed,
    } = facts;
    let have = if installed == 0 {
        "None are on this computer yet.".to_owned()
    } else {
        format!("{installed} on this computer.")
    };
    match family {
        Family::NoIntro => FamilyStatus {
            family,
            name: "No-Intro",
            way: UpdateWay::ImportPack,
            plain: format!(
                "Updated by importing a pack. {have} Download the complete DAT pack from the No-Intro website, then choose the downloaded .zip here."
            ),
            provider_note: Some(
                "No-Intro does not offer a way for programs to download its lists automatically.",
            ),
            actions: vec![
                FamilyAction::OpenProviderPage(NO_INTRO_PAGE),
                FamilyAction::ChoosePack,
            ],
        },
        Family::Tosec => FamilyStatus {
            family,
            name: "TOSEC",
            way: UpdateWay::ImportPack,
            plain: format!(
                "Updated by importing a release pack. {have} Download the latest TOSEC release pack, then choose the downloaded file here."
            ),
            provider_note: Some("TOSEC publishes release packs to download by hand."),
            actions: vec![
                FamilyAction::OpenProviderPage(TOSEC_PAGE),
                FamilyAction::ChoosePack,
            ],
        },
        Family::RedumpGames => FamilyStatus {
            family,
            name: "Redump game lists",
            way: UpdateWay::SuppliedByYou,
            plain: format!(
                "You supply these yourself. {have} Redump does not allow programs to download its game lists, so download a list from Redump, or use the libretro copy, and choose the file here."
            ),
            provider_note: Some(
                "Redump's rules do not permit automatic downloads of its game lists.",
            ),
            actions: vec![FamilyAction::ChoosePack],
        },
        Family::RedumpBios => automatic(
            family,
            "Redump BIOS lists",
            set_up,
            &have,
            "Updated automatically.",
        ),
        Family::MameLists => automatic(
            family,
            "MAME software lists",
            set_up,
            &have,
            "Updated automatically.",
        ),
        Family::Fbneo => FamilyStatus {
            family,
            name: "FBNeo",
            way: UpdateWay::SuppliedByYou,
            plain: format!("You supply this file yourself. {have}"),
            provider_note: None,
            actions: vec![FamilyAction::ChoosePack],
        },
    }
}

fn automatic(
    family: Family,
    name: &'static str,
    set_up: bool,
    have: &str,
    how: &str,
) -> FamilyStatus {
    if set_up {
        FamilyStatus {
            family,
            name,
            way: UpdateWay::Automatic,
            plain: format!("{how} {have}"),
            provider_note: None,
            actions: Vec::new(),
        }
    } else {
        FamilyStatus {
            family,
            name,
            way: UpdateWay::AutomaticNotSetUp,
            plain: "Can be updated automatically, but is not set up yet. One click sets it up and downloads it.".to_owned(),
            provider_note: None,
            actions: vec![FamilyAction::SetUp],
        }
    }
}

/// The one line at the top: how many update by themselves and how many need
/// the person to bring a file.
pub fn top_line(statuses: &[FamilyStatus]) -> String {
    let automatic = statuses
        .iter()
        .filter(|s| s.way == UpdateWay::Automatic)
        .count();
    let to_set_up = statuses
        .iter()
        .filter(|s| s.way == UpdateWay::AutomaticNotSetUp)
        .count();
    let by_hand = statuses
        .iter()
        .filter(|s| matches!(s.way, UpdateWay::ImportPack | UpdateWay::SuppliedByYou))
        .count();
    let mut parts = vec![if automatic == 1 {
        "1 catalogue family updates itself".to_owned()
    } else {
        format!("{automatic} catalogue families update themselves")
    }];
    if to_set_up > 0 {
        parts.push(format!("{to_set_up} can be set up to do so in one click"));
    }
    if by_hand > 0 {
        parts.push(format!(
            "{by_hand} need you to download a file ({} no automatic download)",
            if by_hand == 1 {
                "its provider offers"
            } else {
                "their providers offer"
            }
        ));
    }
    parts.join("; ") + "."
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sandbox_failure_is_not_blamed_on_the_network_or_the_catalogue() {
        let cause = classify_failure("connection refused: dns error", true);
        assert_eq!(cause, FailureCause::SandboxNoNetwork);
        assert_eq!(
            classify_failure("connection refused: dns error", false),
            FailureCause::NoNetwork
        );
        assert_ne!(cause.plain(), FailureCause::NoNetwork.plain());
    }

    #[test]
    fn real_failures_read_differently() {
        assert_eq!(
            classify_failure("HTTP 429 rate limit", false),
            FailureCause::RateLimited
        );
        assert_eq!(
            classify_failure("Redump does not allow automatic downloads", false),
            FailureCause::ProviderRefused
        );
        assert_eq!(
            classify_failure("checksum mismatch", false),
            FailureCause::FailedChecks
        );
        assert_eq!(classify_failure("strange", false), FailureCause::Other);
    }

    #[test]
    fn every_catalogue_gets_one_status_and_a_direct_action() {
        let s = |i, u, c, f: Option<&str>| status_line(i, u, c, f, false);
        assert_eq!(
            s(false, false, false, None).health,
            CatalogueHealth::Missing
        );
        assert_eq!(s(true, true, true, None).health, CatalogueHealth::Outdated);
        assert_eq!(s(true, false, true, None).health, CatalogueHealth::Healthy);
        assert_eq!(
            s(true, false, false, None).health,
            CatalogueHealth::Installed
        );
        let down = s(true, false, true, Some("offline"));
        assert_eq!(down.health, CatalogueHealth::Unavailable);
        assert_eq!(down.action, Some("Try again"));
        assert_eq!(s(true, false, true, None).action, None);
    }

    #[test]
    fn current_with_no_systems_read_is_explained() {
        assert!(coverage_note(true, 0).is_some());
        assert!(coverage_note(true, 3).is_none());
        assert!(coverage_note(false, 0).is_none());
    }

    #[test]
    fn each_family_says_how_it_updates_and_what_to_press() {
        let f = |family, set_up, installed| {
            family_status(FamilyFacts {
                family,
                set_up,
                installed,
            })
        };
        let ni = f(Family::NoIntro, false, 370);
        assert_eq!(ni.way, UpdateWay::ImportPack);
        assert!(ni.plain.contains("370 on this computer"));
        assert!(matches!(ni.actions[0], FamilyAction::OpenProviderPage(_)));
        assert_eq!(ni.actions[1], FamilyAction::ChoosePack);
        assert!(ni.provider_note.is_some());

        let games = f(Family::RedumpGames, true, 3);
        assert_eq!(games.way, UpdateWay::SuppliedByYou);
        assert!(games.plain.contains("does not allow"));

        let mame = f(Family::MameLists, false, 0);
        assert_eq!(mame.way, UpdateWay::AutomaticNotSetUp);
        assert_eq!(mame.actions, vec![FamilyAction::SetUp]);
        assert_eq!(f(Family::MameLists, true, 2).way, UpdateWay::Automatic);
    }

    #[test]
    fn the_top_line_counts_what_updates_itself_and_what_needs_a_file() {
        let all: Vec<FamilyStatus> = [
            (Family::NoIntro, false),
            (Family::Tosec, false),
            (Family::RedumpGames, true),
            (Family::RedumpBios, true),
            (Family::MameLists, false),
        ]
        .into_iter()
        .map(|(family, set_up)| {
            family_status(FamilyFacts {
                family,
                set_up,
                installed: 1,
            })
        })
        .collect();
        assert_eq!(
            top_line(&all),
            "1 catalogue family updates itself; 1 can be set up to do so in one click; 3 need you to download a file (their providers offer no automatic download)."
        );
    }
}
