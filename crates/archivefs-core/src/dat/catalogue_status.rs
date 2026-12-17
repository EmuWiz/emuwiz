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
}
