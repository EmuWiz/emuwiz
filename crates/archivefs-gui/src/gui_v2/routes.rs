//! Stable task locations, independent of legacy tabs and presentation modes.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) enum Section {
    #[default]
    Home,
    Setup,
    Games,
    Saves,
    Duplicates,
    MultiDisc,
    Storage,
    Platforms,
    Check,
    Problems,
    Build,
    Converter,
    Tape,
    Museum,
    Launch,
    Emulators,
    Firmware,
    Mods,
    Artwork,
    Sources,
    Romm,
    Dat,
    Activity,
    History,
    Settings,
    Advanced,
    DatVerification,
    CheatsMods,
    SavesStates,
    EmulatorsFamily,
    Mame,
    ArtworkExtras,
    Conversion,
    OrganisationFamily,
    ProblemsRepair,
    SourcesProviders,
    HistoryUndo,
    AdvancedDiagnostics,
}

pub(super) const SECTIONS: &[Section] = &[
    Section::Home,
    Section::Setup,
    Section::Games,
    Section::Saves,
    Section::Duplicates,
    Section::MultiDisc,
    Section::Storage,
    Section::Platforms,
    Section::Check,
    Section::Problems,
    Section::Build,
    Section::Converter,
    Section::Tape,
    Section::Museum,
    Section::Launch,
    Section::Emulators,
    Section::Firmware,
    Section::Mods,
    Section::Artwork,
    Section::Sources,
    Section::Romm,
    Section::Dat,
    Section::Activity,
    Section::History,
    Section::Settings,
    Section::Advanced,
    Section::DatVerification,
    Section::CheatsMods,
    Section::SavesStates,
    Section::EmulatorsFamily,
    Section::Mame,
    Section::ArtworkExtras,
    Section::Conversion,
    Section::OrganisationFamily,
    Section::ProblemsRepair,
    Section::SourcesProviders,
    Section::HistoryUndo,
    Section::AdvancedDiagnostics,
];

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Setup => "Setup & Doctor",
            Self::Games => "Games",
            Self::Saves => "Saves & States",
            Self::Duplicates => "Duplicates",
            Self::MultiDisc => "Multi-disc games",
            Self::Storage => "Storage",
            Self::Platforms => "Platforms",
            Self::Check => "Identify Games",
            Self::Problems => "Problems & Repair",
            Self::Build => "Organisation",
            Self::Converter => "Converter",
            Self::Tape => "Tape Inspector",
            Self::Museum => "Museum",
            Self::Launch => "Launch",
            Self::Emulators => "Emulator Setup",
            Self::Firmware => "BIOS / Firmware",
            Self::Mods => "Mods & Patches",
            Self::Artwork => "Artwork, Manuals & Extras",
            Self::Sources => "Sources",
            Self::Romm => "RomM Library",
            Self::Dat => "DAT Catalogues",
            Self::Activity => "Activity",
            Self::History => "History",
            Self::Settings => "Settings",
            Self::Advanced => "Advanced",
            Self::DatVerification => "DATs & Verification",
            Self::CheatsMods => "Cheats & Mods",
            Self::SavesStates => "Saves & States",
            Self::EmulatorsFamily => "Emulators",
            Self::Mame => "MAME",
            Self::ArtworkExtras => "Artwork & Extras",
            Self::Conversion => "Conversion",
            Self::OrganisationFamily => "Organisation",
            Self::ProblemsRepair => "Problems & Repair",
            Self::SourcesProviders => "Sources & Providers",
            Self::HistoryUndo => "History & Undo",
            Self::AdvancedDiagnostics => "Advanced / Diagnostics",
        }
    }

    /// The sidebar label. The twelve feature-family overviews share their title
    /// with a task page of the same name (Saves & States, Organisation, Problems &
    /// Repair), so they read "… overview" to stay distinguishable at a glance.
    pub fn sidebar_title(self) -> &'static str {
        match self {
            Self::DatVerification => "DATs & Verification overview",
            Self::CheatsMods => "Cheats & Mods overview",
            Self::SavesStates => "Saves & States overview",
            Self::EmulatorsFamily => "Emulators overview",
            Self::Mame => "MAME overview",
            Self::ArtworkExtras => "Artwork & Extras overview",
            Self::Conversion => "Conversion overview",
            Self::OrganisationFamily => "Organisation overview",
            Self::ProblemsRepair => "Problems & Repair overview",
            Self::SourcesProviders => "Sources & Providers overview",
            Self::HistoryUndo => "History & Undo overview",
            Self::AdvancedDiagnostics => "Advanced / Diagnostics overview",
            other => other.title(),
        }
    }

    pub fn purpose(self) -> &'static str {
        match self {
            Self::Home => "Your games, and the things you can do with them.",
            Self::Setup => "Understand what EmuWiz needs and why a game may not be ready.",
            Self::Games => "The full catalogue list, with its filters and details.",
            Self::Saves => "See which saves are portable, emulator-bound or need careful handling.",
            Self::Duplicates => {
                "Review exact copies without silently collapsing different releases."
            }
            Self::MultiDisc => {
                "Check that every disc of your multi-disc games is present and in order."
            }
            Self::Storage => "See how much space your library uses and what could safely shrink.",
            Self::Platforms => "Choose a system to explore its games.",
            Self::Check => "Find missing, unknown, damaged or mismatched games.",
            Self::Problems => "Review problems and preview a fix before changing anything.",
            Self::Build => {
                "Arrange or publish verified games with a preview before anything changes."
            }
            Self::Converter => "Open the existing verified conversion tools.",
            Self::Tape => "Inspect supported tape images without changing them.",
            Self::Museum => "Browse the existing collection museum by platform.",
            Self::Launch => "Choose a game. EmuWiz checks its setup before starting it.",
            Self::Emulators => {
                "Find installed emulators and see what they need to play your games."
            }
            Self::Firmware => {
                "Review required BIOS and firmware without changing emulator settings."
            }
            Self::Mods => {
                "Find improvements for a game and preview every change before installing."
            }
            Self::Artwork => "Find covers, screenshots and information for your games.",
            Self::Sources => "Find your game folders and choose which ones to include.",
            Self::Romm => "Browse the read-only RomM library snapshot and its provenance.",
            Self::Dat => {
                "Manage the trusted game identification data EmuWiz uses to check releases."
            }
            Self::Activity => "See what is happening, how it is going and what to do next.",
            Self::History => "Review previous changes and the recovery options available for them.",
            Self::Settings => "Adjust this interface without changing your games.",
            Self::Advanced => "Explore detailed tools. Opening this page changes nothing.",
            Self::DatVerification
            | Self::CheatsMods
            | Self::SavesStates
            | Self::EmulatorsFamily
            | Self::Mame
            | Self::ArtworkExtras
            | Self::Conversion
            | Self::OrganisationFamily
            | Self::ProblemsRepair
            | Self::SourcesProviders
            | Self::HistoryUndo
            | Self::AdvancedDiagnostics => family_for_route(&Route::Section(self))
                .map(FeatureFamily::purpose)
                .unwrap_or("Choose a workflow. Opening a shortcut changes nothing."),
        }
    }

    pub fn action(self) -> &'static str {
        match self {
            Self::Check => "Check my games",
            Self::Setup => "Check my setup",
            Self::Duplicates => "Review duplicates",
            Self::MultiDisc => "Check my multi-disc games",
            Self::Storage => "Check my storage",
            Self::Problems => "Review problems",
            Self::Build => "Choose an organisation method",
            Self::Converter => "Open Converter",
            Self::Tape => "Inspect tape media",
            Self::Museum => "Open Museum",
            Self::Emulators => "Check Emulators",
            Self::Firmware => "Inspect BIOS / Firmware",
            Self::Mods => "Choose a game",
            Self::Artwork => "Manage artwork",
            Self::Sources => "Find game folders",
            Self::Romm => "Browse RomM library",
            Self::Dat => "Manage identification data",
            Self::History => "Review previous changes",
            Self::Advanced => "Open specialist tools",
            Self::DatVerification
            | Self::CheatsMods
            | Self::SavesStates
            | Self::EmulatorsFamily
            | Self::Mame
            | Self::ArtworkExtras
            | Self::Conversion
            | Self::OrganisationFamily
            | Self::ProblemsRepair
            | Self::SourcesProviders
            | Self::HistoryUndo
            | Self::AdvancedDiagnostics => "Open family",
            _ => "Browse my games",
        }
    }

    pub fn group(self) -> Option<&'static str> {
        match self {
            Self::Games => Some("LIBRARY"),
            Self::Saves => Some("LIBRARY"),
            Self::Duplicates | Self::MultiDisc => Some("LIBRARY"),
            Self::Launch => Some("PLAY"),
            Self::Mods => Some("TOOLS"),
            Self::Converter | Self::Storage | Self::Tape | Self::Museum => Some("TOOLS"),
            Self::Romm => Some("LIBRARY"),
            Self::DatVerification
            | Self::CheatsMods
            | Self::SavesStates
            | Self::EmulatorsFamily
            | Self::Mame
            | Self::ArtworkExtras
            | Self::Conversion
            | Self::OrganisationFamily
            | Self::ProblemsRepair
            | Self::SourcesProviders
            | Self::HistoryUndo
            | Self::AdvancedDiagnostics => Some("FAMILIES"),
            _ => None,
        }
    }
}

/// The stable information-architecture homes for GUI-v2 workflows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum FeatureFamily {
    DatsVerification,
    CheatsMods,
    SavesStates,
    Emulators,
    Mame,
    ArtworkExtras,
    Conversion,
    Organisation,
    ProblemsRepair,
    SourcesProviders,
    HistoryUndo,
    AdvancedDiagnostics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FamilyVariant {
    Normal,
    Easy,
    Advanced,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FamilyAction {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub route: Route,
    pub variant: FamilyVariant,
}

impl FeatureFamily {
    pub fn label(self) -> &'static str {
        match self {
            Self::DatsVerification => "DATs & Verification",
            Self::CheatsMods => "Cheats & Mods",
            Self::SavesStates => "Saves & States",
            Self::Emulators => "Emulators",
            Self::Mame => "MAME",
            Self::ArtworkExtras => "Artwork & Extras",
            Self::Conversion => "Conversion",
            Self::Organisation => "Organisation",
            Self::ProblemsRepair => "Problems & Repair",
            Self::SourcesProviders => "Sources & Providers",
            Self::HistoryUndo => "History & Undo",
            Self::AdvancedDiagnostics => "Advanced / Diagnostics",
        }
    }

    pub fn purpose(self) -> &'static str {
        match self {
            Self::DatsVerification => {
                "Identify games, review evidence and make safe rename decisions."
            }
            Self::CheatsMods => "Find, apply and keep cheats for your games.",
            Self::SavesStates => "Manage saves, snapshots, restores and memory-card workflows.",
            Self::Emulators => "Set up emulators and review the firmware they require.",
            Self::Mame => "Inspect MAME collections without hiding the existing MAME workflows.",
            Self::ArtworkExtras => {
                "Review a game's artwork, associated manuals and supported extras together."
            }
            Self::Conversion => "Open the existing verified conversion workflows.",
            Self::Organisation => "Choose how verified games are arranged or published.",
            Self::ProblemsRepair => "Review the global problems inbox and safe repair paths.",
            Self::SourcesProviders => "Keep local sources, DATs and remote providers distinct.",
            Self::HistoryUndo => "Review the one authoritative history and its undo options.",
            Self::AdvancedDiagnostics => {
                "Open specialist tools with an explicit explanation of each one."
            }
        }
    }
}

pub(super) fn family_home(family: FeatureFamily) -> Route {
    Route::Section(match family {
        FeatureFamily::DatsVerification => Section::DatVerification,
        FeatureFamily::CheatsMods => Section::CheatsMods,
        FeatureFamily::SavesStates => Section::SavesStates,
        FeatureFamily::Emulators => Section::EmulatorsFamily,
        FeatureFamily::Mame => Section::Mame,
        FeatureFamily::ArtworkExtras => Section::ArtworkExtras,
        FeatureFamily::Conversion => Section::Conversion,
        FeatureFamily::Organisation => Section::OrganisationFamily,
        FeatureFamily::ProblemsRepair => Section::ProblemsRepair,
        FeatureFamily::SourcesProviders => Section::SourcesProviders,
        FeatureFamily::HistoryUndo => Section::HistoryUndo,
        FeatureFamily::AdvancedDiagnostics => Section::AdvancedDiagnostics,
    })
}

pub(super) fn family_for_route(route: &Route) -> Option<FeatureFamily> {
    if matches!(route, Route::BrowsePlay | Route::BrowsePlayGame(_)) {
        return None;
    }
    let section = route.section();
    Some(match section {
        Section::Check | Section::Dat | Section::DatVerification => FeatureFamily::DatsVerification,
        Section::Mods | Section::CheatsMods => FeatureFamily::CheatsMods,
        Section::Saves | Section::SavesStates => FeatureFamily::SavesStates,
        Section::Emulators | Section::Firmware | Section::EmulatorsFamily => {
            FeatureFamily::Emulators
        }
        Section::Mame => FeatureFamily::Mame,
        Section::Artwork | Section::ArtworkExtras | Section::Museum => FeatureFamily::ArtworkExtras,
        Section::Converter | Section::Storage | Section::Conversion => FeatureFamily::Conversion,
        Section::Build | Section::OrganisationFamily | Section::Games | Section::Launch => {
            FeatureFamily::Organisation
        }
        Section::Problems | Section::ProblemsRepair | Section::Duplicates | Section::MultiDisc => {
            FeatureFamily::ProblemsRepair
        }
        Section::Sources | Section::Romm | Section::SourcesProviders => {
            FeatureFamily::SourcesProviders
        }
        Section::History | Section::Activity | Section::HistoryUndo => FeatureFamily::HistoryUndo,
        Section::Advanced | Section::Settings | Section::Tape | Section::AdvancedDiagnostics => {
            FeatureFamily::AdvancedDiagnostics
        }
        Section::Home => return None,
        Section::Platforms => FeatureFamily::Organisation,
        Section::Setup => FeatureFamily::AdvancedDiagnostics,
    })
}

pub(super) fn family_children(family: FeatureFamily) -> Vec<FamilyAction> {
    use FamilyVariant::{Advanced, Easy, Normal};
    let action = |id, label, description, route, variant| FamilyAction {
        id,
        label,
        description,
        route,
        variant,
    };
    match family {
        FeatureFamily::DatsVerification => vec![
            action(
                "check",
                "Identify Games",
                "Find missing, unknown, damaged or mismatched games.",
                Route::Section(Section::Check),
                Normal,
            ),
            action(
                "quick-rename",
                "Quick Rename",
                "Rename files to their verified catalogue names after a preview.",
                Route::RenameGames,
                Easy,
            ),
            action(
                "advanced-rename",
                "Advanced Rename",
                "Review the full organisation and preview workflow.",
                Route::Section(Section::Build),
                Advanced,
            ),
            action(
                "dat-management",
                "DAT Catalogues",
                "Manage trusted identification data.",
                Route::Section(Section::Dat),
                Normal,
            ),
            action(
                "repair",
                "Repair from DAT evidence",
                "Review repair candidates in the global problems inbox.",
                Route::Section(Section::Problems),
                Normal,
            ),
            action(
                "history",
                "History",
                "Review the authoritative change history.",
                Route::Section(Section::History),
                Normal,
            ),
        ],
        FeatureFamily::CheatsMods => vec![
            action(
                "cheats",
                "Cheats",
                "Open the existing cheats and mods workflow.",
                Route::Section(Section::Mods),
                Normal,
            ),
            action(
                "mods",
                "Mods",
                "Browse available game improvements.",
                Route::Section(Section::Mods),
                Normal,
            ),
            action(
                "conflicts",
                "Conflicts",
                "Review problems that need attention.",
                Route::Section(Section::Problems),
                Normal,
            ),
            action(
                "installed",
                "Installed",
                "Review the existing installed-mod workflow.",
                Route::Section(Section::Mods),
                Normal,
            ),
            action(
                "history",
                "History",
                "Review the authoritative change history.",
                Route::Section(Section::History),
                Normal,
            ),
        ],
        FeatureFamily::SavesStates => vec![
            action(
                "saves",
                "Saves",
                "Review portable and emulator-bound saves.",
                Route::Section(Section::Saves),
                Normal,
            ),
            action(
                "snapshots",
                "Snapshots",
                "Open the existing saves and states inventory.",
                Route::Section(Section::Saves),
                Normal,
            ),
            action(
                "restore",
                "Restore",
                "Review restore options in the saves workflow.",
                Route::Section(Section::Saves),
                Normal,
            ),
            action(
                "memory-cards",
                "Memory Cards",
                "Review memory-card state in the saves workflow.",
                Route::Section(Section::Saves),
                Normal,
            ),
            action(
                "history",
                "History",
                "Review the authoritative change history.",
                Route::Section(Section::History),
                Normal,
            ),
        ],
        FeatureFamily::Emulators => vec![
            action(
                "setup",
                "Emulator Setup",
                "Find installed emulators and their requirements.",
                Route::Section(Section::Emulators),
                Normal,
            ),
            action(
                "firmware",
                "BIOS / Firmware",
                "Review required firmware without changing settings.",
                Route::Section(Section::Firmware),
                Normal,
            ),
        ],
        FeatureFamily::Mame => vec![
            action(
                "health",
                "Health",
                "See whether the current MAME collection is healthy or needs attention.",
                Route::MameWorkflow,
                Normal,
            ),
            action(
                "repair",
                "Repair",
                "Review exact local evidence for missing or wrong members before changing anything.",
                Route::MameWorkflow,
                Normal,
            ),
            action(
                "reconstruction",
                "Reconstruction",
                "Preview a complete merged set from verified parent, clone, and member evidence.",
                Route::MameWorkflow,
                Normal,
            ),
            action(
                "verify",
                "Verify",
                "Check the current result; old repair receipts never replace current evidence.",
                Route::MameWorkflow,
                Normal,
            ),
            action(
                "playing-library",
                "Playing Library",
                "Create a clean play-focused view without changing the archival collection.",
                Route::MameWorkflow,
                Normal,
            ),
            action(
                "problems",
                "Problems",
                "Review set and member evidence inside the MAME workflow.",
                Route::MameWorkflow,
                Normal,
            ),
            action(
                "history-undo",
                "History & Undo",
                "Review previous repairs and reconstruction receipts separately from current health.",
                Route::MameWorkflow,
                Normal,
            ),
        ],
        FeatureFamily::ArtworkExtras => vec![action(
            "artwork-manuals-extras",
            "Artwork, Manuals & Extras",
            "Review the selected game's artwork, associated manuals and supported extras together.",
            Route::Section(Section::Artwork),
            Normal,
        )],
        FeatureFamily::Conversion => vec![
            action(
                "disc-conversion",
                "Disc Conversion",
                "Review supported disc conversion formats and safety before applying.",
                Route::Section(Section::Converter),
                Normal,
            ),
            action(
                "conversion-history",
                "History & Undo",
                "Review completed operations and available undo actions.",
                Route::Section(Section::History),
                Normal,
            ),
        ],
        FeatureFamily::Organisation => vec![
            action(
                "easy-organiser",
                "Easy Organiser",
                "Choose a guided organisation workflow.",
                Route::Section(Section::Build),
                Easy,
            ),
            action(
                "advanced-organiser",
                "Advanced Organiser",
                "Review specialist organisation options.",
                Route::Section(Section::Build),
                Advanced,
            ),
            action(
                "playing-library",
                "Playing Library",
                "Open the existing playing-library projection.",
                Route::Section(Section::Build),
                Normal,
            ),
            action(
                "history",
                "History",
                "Review the authoritative change history.",
                Route::Section(Section::History),
                Normal,
            ),
        ],
        FeatureFamily::ProblemsRepair => vec![
            action(
                "inbox",
                "Problems Inbox",
                "Review all currently known problems.",
                Route::Section(Section::Problems),
                Normal,
            ),
            action(
                "repair",
                "Repair",
                "Preview safe repair paths before anything changes.",
                Route::Section(Section::Problems),
                Normal,
            ),
            action(
                "empty-folders",
                "Check for empty folders",
                "Find folders with nothing in them. You choose what goes, with Undo.",
                Route::EmptyFolders,
                Normal,
            ),
            action(
                "history",
                "History",
                "Review repair history and undo options.",
                Route::Section(Section::History),
                Normal,
            ),
        ],
        FeatureFamily::SourcesProviders => vec![
            action(
                "local",
                "Local Sources",
                "Manage configured local game folders.",
                Route::Section(Section::Sources),
                Normal,
            ),
            action(
                "dat-sources",
                "DAT Sources",
                "Manage trusted DAT sources.",
                Route::Section(Section::Dat),
                Normal,
            ),
            action(
                "providers",
                "Metadata Providers",
                "Review provider configuration without merging concepts.",
                Route::Section(Section::Sources),
                Normal,
            ),
            action(
                "romm",
                "RomM",
                "Browse the read-only RomM snapshot.",
                Route::Section(Section::Romm),
                Normal,
            ),
            action(
                "remote-health",
                "Remote Health",
                "Review provider health in Sources.",
                Route::Section(Section::Sources),
                Normal,
            ),
        ],
        FeatureFamily::HistoryUndo => vec![
            action(
                "history",
                "History",
                "Open the one authoritative history system.",
                Route::Section(Section::History),
                Normal,
            ),
            action(
                "activity",
                "Activity",
                "See current and recent work.",
                Route::Section(Section::Activity),
                Normal,
            ),
            action(
                "undo",
                "Undo",
                "Review undo options in History.",
                Route::Section(Section::History),
                Normal,
            ),
        ],
        FeatureFamily::AdvancedDiagnostics => vec![
            action(
                "advanced",
                "Advanced Tools",
                "Open specialist tools explicitly.",
                Route::Section(Section::Advanced),
                Advanced,
            ),
            action(
                "diagnostics",
                "Diagnostics",
                "Review setup and diagnostic workflows.",
                Route::Section(Section::Setup),
                Normal,
            ),
            action(
                "tape",
                "Tape Inspector",
                "Inspect supported tape media.",
                Route::Section(Section::Tape),
                Normal,
            ),
            action(
                "settings",
                "Settings",
                "Adjust this interface without changing games.",
                Route::Section(Section::Settings),
                Normal,
            ),
        ],
    }
}

/// Native Blue pages for tools that used to open only in the legacy window
/// (Batch 10, boards `D11-LG-*`). Each one has its own module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) enum ToolPage {
    AlternativeProviders,
    NeedsAttention,
    Mounts,
    MediaSets,
    SaveContinuity,
    ViewHistory,
    LibraryViews,
    GameCollections,
    PlatformAliases,
    DatabaseStatus,
    CheatExtras,
    HostDiagnostics,
    NetplayPreview,
    HomebrewBrowser,
    PatchPackagePreview,
    ProfileSettings,
    Graphics,
    WhdloadOptions,
    OpticalCompare,
    SourceImpact,
    ArcadeShelf,
    ArcadeGames,
    Vita3kTitles,
    Rpcs3Installed,
    OpenRct2,
    FolderCheck,
    Relocation,
    MemoryCards,
    SaveManager,
    SaveEditor,
    GameRecovery,
    HexWorkshop,
    WhatsNew,
    RecentlyPlayed,
    ModsPatches,
    RosettaMuseum,
    ResearchCentre,
    UnknownGames,
}

impl ToolPage {
    pub const ALL: [Self; 38] = [
        Self::AlternativeProviders,
        Self::NeedsAttention,
        Self::Mounts,
        Self::MediaSets,
        Self::SaveContinuity,
        Self::ViewHistory,
        Self::LibraryViews,
        Self::GameCollections,
        Self::PlatformAliases,
        Self::DatabaseStatus,
        Self::CheatExtras,
        Self::HostDiagnostics,
        Self::NetplayPreview,
        Self::HomebrewBrowser,
        Self::PatchPackagePreview,
        Self::ProfileSettings,
        Self::Graphics,
        Self::WhdloadOptions,
        Self::OpticalCompare,
        Self::SourceImpact,
        Self::ArcadeShelf,
        Self::ArcadeGames,
        Self::Vita3kTitles,
        Self::Rpcs3Installed,
        Self::OpenRct2,
        Self::FolderCheck,
        Self::Relocation,
        Self::MemoryCards,
        Self::SaveManager,
        Self::SaveEditor,
        Self::GameRecovery,
        Self::HexWorkshop,
        Self::WhatsNew,
        Self::RecentlyPlayed,
        Self::ModsPatches,
        Self::RosettaMuseum,
        Self::ResearchCentre,
        Self::UnknownGames,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::AlternativeProviders => "Alternative-provider requirements",
            Self::NeedsAttention => "Needs Attention",
            Self::Mounts => "Mounts",
            Self::MediaSets => "Media Sets",
            Self::SaveContinuity => "Play sessions & save history",
            Self::ViewHistory => "Library View History",
            Self::LibraryViews => "Library Views",
            Self::GameCollections => "Game Collections",
            Self::PlatformAliases => "Platform aliases",
            Self::DatabaseStatus => "Database status",
            Self::PatchPackagePreview => "Patch-package inspection",
            Self::ProfileSettings => "Per-game settings explanation",
            Self::Graphics => "Graphics",
            Self::WhdloadOptions => "WHDLoad ToolType review",
            Self::OpticalCompare => "Compare optical layouts",
            Self::SourceImpact => "Source-location impact preview",
            Self::HomebrewBrowser => "Homebrew",
            Self::NetplayPreview => "Netplay comparison",
            Self::HostDiagnostics => "Host capability diagnostics",
            Self::CheatExtras => "Providers and code previews",
            Self::ArcadeShelf => "Virtual Arcade Shelf",
            Self::ArcadeGames => "Playable Arcade Games",
            Self::Vita3kTitles => "PlayStation Vita (Vita3K) titles",
            Self::Rpcs3Installed => "PlayStation 3 games installed in RPCS3",
            Self::OpenRct2 => "RollerCoaster Tycoon 2 via OpenRCT2 (alternative)",
            Self::FolderCheck => "Organise Library",
            Self::Relocation => "Move a game between library folders",
            Self::MemoryCards => "Memory cards",
            Self::SaveManager => "Save Manager",
            Self::SaveEditor => "Save Editor",
            Self::GameRecovery => "Game recovery",
            Self::HexWorkshop => "Hex Workshop",
            Self::WhatsNew => "What's New",
            Self::RecentlyPlayed => "Recently Played",
            Self::ModsPatches => "Mods & Patches",
            Self::RosettaMuseum => "ROSETTA Museum",
            Self::ResearchCentre => "Research Centre",
            Self::UnknownGames => "Identify unknown games",
        }
    }

    pub fn purpose(self) -> &'static str {
        match self {
            Self::AlternativeProviders => {
                "Compare supplied provider requirements and original-asset observations."
            }
            Self::NeedsAttention => {
                "Current saved evidence, with actions in the workflows that own it."
            }
            Self::Mounts => "Choose archives, review destinations, and mount the ready queue.",
            Self::MediaSets => "Inspect multi-media releases and their read-only swap plans.",
            Self::SaveContinuity => {
                "See the play sessions EmuWiz recorded and the save snapshots it holds. Looking only: nothing is restored or changed."
            }
            Self::LibraryViews => {
                "Show your library as folders of links. Your games are not moved."
            }
            Self::GameCollections => "Hand-picked sets of games, such as favourites or a theme.",
            Self::ViewHistory => {
                "Every Library View Apply or Remove EmuWiz has recorded to disk, newest first."
            }
            Self::PlatformAliases => "Teach EmuWiz what your folder names mean.",
            Self::DatabaseStatus => "Where EmuWiz keeps what it knows about your library.",
            Self::PatchPackagePreview => {
                "Inspect patches and untrusted package metadata without applying anything."
            }
            Self::ProfileSettings => "Classify pasted emulator settings without applying them.",
            Self::Graphics => "Picture styles, shaders and display options for the games you play.",
            Self::WhdloadOptions => {
                "Explain supplied ToolTypes and Config metadata without changing an installation."
            }
            Self::OpticalCompare => {
                "Compare two local CUE structures without claiming payload preservation."
            }
            Self::SourceImpact => {
                "Preview one library source at a new folder without relocating anything."
            }
            Self::HomebrewBrowser => {
                "Find homebrew games, download a checked selection of free ones, and play them."
            }
            Self::NetplayPreview => {
                "Compare two manually supplied peer observations without connecting."
            }
            Self::HostDiagnostics => {
                "Observe CPU and memory facts while keeping unknown graphics and emulator requirements explicit."
            }
            Self::CheatExtras => {
                "Licences for open and local cheat providers, and read-only code previews."
            }
            Self::ArcadeShelf => {
                "Browse your covers on one shelf per system, then open Game Details for any game."
            }
            Self::ArcadeGames => {
                "See which of your arcade games your MAME can play, which EmuWiz can repair for it, and what the others miss. Your files are never changed."
            }
            Self::Vita3kTitles => {
                "Start a title that is already installed in Vita3K; EmuWiz installs and changes nothing."
            }
            Self::Rpcs3Installed => {
                "See and start the games RPCS3 already has installed; EmuWiz installs, moves and changes nothing there."
            }
            Self::OpenRct2 => {
                "Play RollerCoaster Tycoon 2 with an OpenRCT2 you installed, using your own game folder; nothing is installed or copied."
            }
            Self::FolderCheck => {
                "Identify every game by its content, then move games in the wrong system folder (or with no known system) after one preview and approval. Undo puts them back."
            }
            Self::Relocation => {
                "Move a game (with all its files) to another library folder or drive after one preview and approval. Recover or undo moves, and free up the space of kept originals."
            }
            Self::SaveManager => {
                "Your PS1, PS2 and Dreamcast saves and save states by game: see what you have, back it up and export it, and restore a whole memory card from its backup. A card is replaced only after you confirm, with a backup and Undo."
            }
            Self::SaveEditor => {
                "Change money, lives, items and other values in a saved game. You see every original and proposed value first; a replaced save is backed up and can be undone."
            }
            Self::MemoryCards => {
                "See the saves on PS1 and PS2 memory cards and Dreamcast VMUs, and back a card up. PS1 and PS2 saves can be copied in and out. A card is never changed: every result is a separate file."
            }
            Self::GameRecovery => {
                "See why a game cannot start, with the evidence, and let EmuWiz prepare a verified playable copy where that is safe. Your game file is only read; a copy is made of new files after you confirm."
            }
            Self::HexWorkshop => {
                "Look at the bytes and checksums of any ROM, save or file, change bytes on a copy, compare two files, and export the changes as a new file or an IPS or BPS patch. The original is only read."
            }
            Self::RecentlyPlayed => {
                "The games you played from EmuWiz, newest first, with how long you played and a button to play again. Launches where no emulator started are kept apart."
            }
            Self::ModsPatches => {
                "Patches, translations and other changes to a game, each previewed first and kept with an Undo."
            }
            Self::RosettaMuseum => {
                "Hidden menus, debug features and unused content: documented, independently verified and still unresolved."
            }
            Self::ResearchCentre => {
                "Investigate games from your library for hidden features, using an AI model you run yourself."
            }
            Self::WhatsNew => {
                "The features added since the last build you installed, each with a button that opens it."
            }
            Self::UnknownGames => {
                "List games EmuWiz cannot yet name, and optionally ask Hasheous what they are by SHA-1. Proposals only; nothing is changed."
            }
        }
    }

    /// The section whose sidebar row and family the page belongs to.
    pub fn home(self) -> Section {
        match self {
            Self::AlternativeProviders => Section::Launch,
            Self::NeedsAttention => Section::Problems,
            Self::Mounts => Section::Storage,
            Self::MediaSets => Section::MultiDisc,
            Self::SaveContinuity => Section::Saves,
            Self::ViewHistory | Self::LibraryViews => Section::Build,
            Self::GameCollections => Section::Games,
            Self::PlatformAliases => Section::Settings,
            Self::DatabaseStatus => Section::Settings,
            Self::PatchPackagePreview => Section::Mods,
            Self::ProfileSettings | Self::Graphics => Section::Emulators,
            Self::WhdloadOptions => Section::Mods,
            Self::OpticalCompare => Section::Converter,
            Self::SourceImpact => Section::Sources,
            Self::HomebrewBrowser => Section::Games,
            Self::NetplayPreview => Section::Launch,
            Self::HostDiagnostics => Section::Setup,
            Self::CheatExtras => Section::Mods,
            Self::ArcadeShelf | Self::ArcadeGames => Section::Games,
            Self::Vita3kTitles => Section::Games,
            Self::Rpcs3Installed => Section::Games,
            Self::OpenRct2 => Section::Games,
            Self::FolderCheck => Section::Games,
            Self::Relocation => Section::Games,
            Self::MemoryCards | Self::SaveEditor | Self::SaveManager => Section::Saves,
            Self::GameRecovery => Section::Problems,
            Self::HexWorkshop => Section::Mods,
            Self::WhatsNew | Self::RecentlyPlayed => Section::Home,
            Self::ModsPatches | Self::RosettaMuseum | Self::ResearchCentre => Section::Mods,
            Self::UnknownGames => Section::Games,
        }
    }

    /// The breadcrumb parent, as on the board.
    pub(super) fn parent_label(self) -> &'static str {
        match self {
            Self::AlternativeProviders => "Games & collection",
            Self::NeedsAttention => "Health & Recovery",
            Self::Mounts => "Tools",
            Self::MediaSets => "Multi-disc games",
            Self::SaveContinuity => "Saves & States",
            Self::ViewHistory | Self::LibraryViews => "Organise & Export",
            Self::GameCollections => "Games & collection",
            Self::PlatformAliases | Self::DatabaseStatus => "Settings",
            Self::PatchPackagePreview => "Tools",
            Self::ProfileSettings | Self::Graphics => "Tools",
            Self::WhdloadOptions => "Tools",
            Self::OpticalCompare => "Tools",
            Self::SourceImpact => "Tools",
            Self::HomebrewBrowser => "Tools",
            Self::NetplayPreview => "Games & collection",
            Self::HostDiagnostics => "Tools",
            Self::CheatExtras => "Enhance",
            Self::ArcadeShelf | Self::ArcadeGames => "Games & collection",
            Self::Vita3kTitles => "Games & collection",
            Self::Rpcs3Installed => "Games & collection",
            Self::OpenRct2 => "Games & collection",
            Self::FolderCheck => "Games & collection",
            Self::Relocation => "Games & collection",
            Self::MemoryCards | Self::SaveEditor | Self::SaveManager => "Saves & States",
            Self::GameRecovery => "Health & Recovery",
            Self::HexWorkshop => "Tools",
            Self::WhatsNew | Self::RecentlyPlayed => "Home",
            Self::ModsPatches | Self::RosettaMuseum | Self::ResearchCentre => "Mods & Patches",
            Self::UnknownGames => "Games & collection",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Route {
    #[default]
    Home,
    BrowsePlay,
    BrowsePlayGame(i64),
    MameWorkflow,
    TosecInventory,
    Section(Section),
    Game(i64),
    /// The one place a game's identity is explained and, where it failed to
    /// verify automatically, finished.
    ReviewIdentity(i64),
    QuickRename,
    /// The one simplified Rename Games page (every rename shortcut lands here).
    RenameGames,
    /// The platform-first Check My Games flow for one canonical platform, so
    /// the destination already knows which platform the person came from.
    PlatformCheck(String),
    /// Game Details' one-game DAT check: reads and saves only this game.
    GameCheck(i64),
    /// Read-only comparison of the files in the game folders with the catalogue.
    LibraryFiles,
    /// Folders of the library with nothing in them, and their removal.
    EmptyFolders,
    /// Systems confirmed once for whole folders, with bulk confirmation.
    FolderSystems,
    /// Your game folders: rescan, add a folder, and each folder's games and drive state.
    LibraryFolders,
    /// A native page for a former legacy-only tool.
    Tool(ToolPage),
    Task {
        section: Section,
        game: i64,
    },
    /// The Cheat Finder for one game ("Find a value myself"). Never saved
    /// as a place to reopen: [`migrate_route`] turns it back into the
    /// game's Mods & Patches page, so reopening EmuWiz never starts a game.
    CheatFinder(i64),
}

impl Route {
    pub fn section(&self) -> Section {
        match self {
            Self::Home => Section::Home,
            Self::BrowsePlay | Self::BrowsePlayGame(_) => Section::Games,
            Self::MameWorkflow => Section::Mame,
            Self::TosecInventory => Section::Dat,
            Self::Section(section) | Self::Task { section, .. } => *section,
            Self::CheatFinder(_) => Section::Mods,
            Self::Game(_) => Section::Games,
            Self::ReviewIdentity(_) => Section::Check,
            Self::QuickRename => Section::Dat,
            Self::RenameGames => Section::Games,
            Self::PlatformCheck(_) => Section::Check,
            Self::GameCheck(_) => Section::Check,
            Self::LibraryFiles | Self::EmptyFolders => Section::Problems,
            Self::FolderSystems => Section::Check,
            Self::LibraryFolders => Section::Sources,
            Self::Tool(tool) => tool.home(),
        }
    }
    pub fn game(&self) -> Option<i64> {
        match self {
            Self::BrowsePlayGame(id) => Some(*id),
            Self::Game(id)
            | Self::ReviewIdentity(id)
            | Self::GameCheck(id)
            | Self::CheatFinder(id)
            | Self::Task { game: id, .. } => Some(*id),
            _ => None,
        }
    }

    /// The same route with its game id replaced.
    pub fn with_game(&self, new: i64) -> Self {
        match self {
            Self::BrowsePlayGame(_) => Self::BrowsePlayGame(new),
            Self::Game(_) => Self::Game(new),
            Self::ReviewIdentity(_) => Self::ReviewIdentity(new),
            Self::GameCheck(_) => Self::GameCheck(new),
            Self::CheatFinder(_) => Self::CheatFinder(new),
            Self::Task { section, .. } => Self::Task {
                section: *section,
                game: new,
            },
            other => other.clone(),
        }
    }
}

/// Presentation-only location labels for the app chrome. Navigation remains
/// owned by `Route` and `Router`.
/// The sidebar names of the destinations whose pages must carry exactly that
/// name as their title and breadcrumb.
const SIDEBAR_NAMED: &[&str] = &[
    "duplicates",
    "dat-catalogues",
    "storage",
    "import-export",
    "repair",
    "history",
    "save-centre",
    "memory-cards",
];

/// The sidebar name of `route` when it is exactly one of those destinations.
pub(super) fn sidebar_name(route: &Route) -> Option<&'static str> {
    super::nav_groups::ENTRIES
        .iter()
        .filter(|entry| SIDEBAR_NAMED.contains(&entry.id))
        .find(|entry| entry.route().as_ref() == Some(route))
        .map(|entry| entry.label)
}

pub(super) fn breadcrumb_labels(route: &Route, game_title: Option<&str>) -> Vec<String> {
    if let Some(name) = sidebar_name(route) {
        return vec![name.to_string()];
    }
    if matches!(route, Route::BrowsePlay | Route::BrowsePlayGame(_)) {
        let mut labels = vec!["Game Library".to_string()];
        if let Some(game_title) = game_title.filter(|title| !title.trim().is_empty()) {
            labels.push(game_title.to_string());
        }
        return labels;
    }
    if matches!(route, Route::RenameGames) {
        return vec!["Your Collection".into(), "Rename Games".into()];
    }
    if matches!(route, Route::QuickRename) {
        return vec!["DATs & Verification".into(), "Quick Rename".into()];
    }
    if matches!(route, Route::CheatFinder(_)) {
        let mut labels = vec!["Cheats & Mods".to_string(), "Mods & Patches".to_string()];
        if let Some(game_title) = game_title.filter(|title| !title.trim().is_empty()) {
            labels.push(game_title.to_string());
        }
        labels.push("Find a value".to_string());
        return labels;
    }
    if matches!(route, Route::FolderSystems) {
        return vec!["Detect Systems".into()];
    }
    if matches!(route, Route::LibraryFolders) {
        return vec!["Library".into(), "Manage Existing Folders".into()];
    }
    if matches!(route, Route::EmptyFolders) {
        return vec!["Problems & Repair".into(), "Empty folders".into()];
    }
    if matches!(route, Route::LibraryFiles) {
        return vec!["Problems & Repair".into(), "Library files check".into()];
    }
    if let Route::Tool(tool) = route {
        return vec![tool.parent_label().into(), tool.title().into()];
    }
    if let Route::PlatformCheck(platform) = route {
        return vec!["Identify Games".into(), platform.clone()];
    }
    if matches!(route, Route::ReviewIdentity(_) | Route::GameCheck(_)) {
        let mut labels = vec!["Games".to_string()];
        if let Some(game_title) = game_title.filter(|title| !title.trim().is_empty()) {
            labels.push(game_title.to_string());
        }
        labels.push(
            if matches!(route, Route::GameCheck(_)) {
                "Check this game"
            } else {
                "Review identity"
            }
            .to_string(),
        );
        return labels;
    }
    if matches!(route, Route::Game(_)) {
        // Game Details is opened from the Games library, not from Organisation.
        let mut labels = vec!["Games".to_string()];
        if let Some(game_title) = game_title.filter(|title| !title.trim().is_empty()) {
            labels.push(game_title.to_string());
        }
        return labels;
    }
    if matches!(route, Route::Section(Section::Games)) {
        return vec!["Games".into()];
    }
    let section = route.section();
    let mut labels = family_for_route(route)
        .map(|family| vec![family.label().to_string()])
        .unwrap_or_default();
    let title = section.title().to_string();
    if labels.is_empty() {
        labels.push(title);
    } else if labels.last() != Some(&title) && section != Section::Games {
        labels.push(title);
    }
    if let Some(game_title) = game_title.filter(|title| !title.trim().is_empty()) {
        labels.push(game_title.to_string());
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::{Route, Section, breadcrumb_labels, family_for_route};

    #[test]
    fn game_details_breadcrumb_is_games_then_the_title() {
        assert_eq!(
            breadcrumb_labels(&Route::Game(7), Some("Pac-Man")),
            ["Games", "Pac-Man"]
        );
        assert_eq!(breadcrumb_labels(&Route::Game(7), None), ["Games"]);
    }

    #[test]
    fn breadcrumbs_follow_route_and_selected_game_context() {
        assert_eq!(breadcrumb_labels(&Route::Home, None), ["Home"]);
        assert_eq!(
            breadcrumb_labels(&Route::Section(Section::Games), None),
            ["Games"]
        );
        assert_eq!(
            breadcrumb_labels(&Route::Section(Section::Check), None),
            ["DATs & Verification", "Identify Games"]
        );
        assert_eq!(
            breadcrumb_labels(
                &Route::Task {
                    section: Section::Mods,
                    game: 7
                },
                Some("Pac-Man")
            ),
            ["Cheats & Mods", "Mods & Patches", "Pac-Man"]
        );
        assert_eq!(
            breadcrumb_labels(&Route::QuickRename, None),
            ["DATs & Verification", "Quick Rename"]
        );
        assert_eq!(Route::QuickRename.section(), Section::Dat);
    }

    #[test]
    fn browse_play_is_a_presentation_route_outside_feature_families() {
        assert_eq!(Route::BrowsePlay.section(), Section::Games);
        assert_eq!(Route::BrowsePlayGame(7).game(), Some(7));
        assert_eq!(family_for_route(&Route::BrowsePlay), None);
        assert_eq!(
            breadcrumb_labels(&Route::BrowsePlayGame(7), Some("Pac-Man")),
            ["Game Library", "Pac-Man"]
        );
    }
}

/// Migrate routes written by the pre-retirement shell.  `Advanced` used to
/// be the normal DAT page; it now intentionally names the specialist escape.
pub(super) fn migrate_route(route: Route) -> Route {
    match route {
        Route::Section(Section::Advanced) => Route::Section(Section::Dat),
        // Reopening EmuWiz never starts a game: back to Mods & Patches.
        Route::CheatFinder(game) => Route::Task {
            section: Section::Mods,
            game,
        },
        route => route,
    }
}

#[derive(Default)]
pub(super) struct Router {
    pub current: Route,
    back: Vec<Route>,
}

impl Router {
    pub fn go(&mut self, route: Route) {
        if self.current == route {
            return;
        }
        self.back.push(self.current.clone());
        if self.back.len() > 64 {
            self.back.remove(0);
        }
        self.current = route;
    }
    pub fn back(&mut self) {
        self.current = self.back.pop().unwrap_or(Route::Home);
    }

    /// Re-points every remembered game id (current page and back stack).
    pub fn remap_games(&mut self, resolve: impl Fn(i64) -> i64) {
        let remap = |route: &Route| match route.game() {
            Some(id) if resolve(id) != id => route.with_game(resolve(id)),
            _ => route.clone(),
        };
        self.current = remap(&self.current);
        for route in &mut self.back {
            *route = remap(route);
        }
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }
}

pub(super) const HOME_TASKS: &[(Section, &str, &str, &str)] = &[
    (
        Section::Setup,
        "Setup & Doctor",
        "See what EmuWiz can use now, what needs attention, and the next safe step.",
        "Check my setup",
    ),
    (
        Section::Games,
        "Browse My Games",
        "Find a game, see its information and get ready to play.",
        "Browse my games",
    ),
    (
        Section::Check,
        "Check My Games",
        "Find missing, unknown, damaged or mismatched games.",
        "Check my games",
    ),
    (
        Section::Problems,
        "Fix Problems",
        "Understand problems and preview safe repairs.",
        "Review problems",
    ),
    (
        Section::Build,
        "Organisation",
        "Arrange verified games or prepare a linked library for your frontend.",
        "Choose an organisation method",
    ),
    (
        Section::Mods,
        "Mods & Patches",
        "Choose a game and explore its available improvements.",
        "Choose a game",
    ),
    (
        Section::Launch,
        "Play",
        "Choose a game and check that it is ready to start.",
        "Choose a game to play",
    ),
];
