//! Patch, cheat, preview, and shared transaction foundations.
//!
//! RetroArch bezel ownership is exported below only after the same shared
//! transaction contract used by the other write-capable adapters.
//!
//! The original read-only PCSX2 metadata adapter remains available in
//! `pcsx2.rs`. The install-capable PCSX2 path is deliberately separate:
//! `pcsx2_identity`, `pcsx2_provider`, `pcsx2_pnach`, and
//! `pcsx2_install_plan` turn an exact existing identity and approved provider
//! record into a staged normal-cheats PNACH. The staged artifact then uses
//! the same preview, confirmation, journal, backup, atomic apply, and rollback
//! machinery as the other write-capable adapters.
//!
//! `retroarch` (added after PCSX2) is a second, independent preview: it
//! does not implement `EmulatorAdapter` and does not produce an
//! [`AdvisoryPatchPlan`] - see that module's own doc comment for why, and
//! `docs/RETROARCH_PATCH_PREVIEW.md` for the full design record. Nothing
//! in this top-level module or in `adapter.rs`/`matching.rs`/`pcsx2.rs`/
//! `retrieval.rs` was changed to add it; every PCSX2 type, plan ID, JSON
//! shape, and CLI output listed above remains exactly as it was.

mod action_replay;
mod adapter;
mod amiga_whdload_local;
mod azahar_local;
mod bsfree;
mod bsfree_gamecube;
mod bsfree_wii;
mod cemu_graphic_pack;
mod cemu_local;
mod cheat_applicability;
mod cheat_cache_lock;
mod cheat_cache_maintenance;
mod cheat_candidates;
mod cheat_catalogue;
mod cheat_compatibility;
#[cfg(test)]
mod cheat_consolidation_tests;
#[cfg(all(test, unix))]
mod chosen_copy_binding_tests;
/// Synthetic WHDLoad slave and inspection fixtures shared with the launch tests.
#[cfg(test)]
pub(crate) use whdload_trainer_discovery::tests as whdload_trainer_discovery_fixtures;
#[cfg(unix)]
pub mod anchored_fs;
mod cheat_behaviour;
mod cheat_code_form;
mod cheat_conversion;
mod cheat_coverage;
mod cheat_history;
mod cheat_install_plan;
mod cheat_install_result;
mod cheat_installer;
mod cheat_ir;
mod cheat_journey;
mod cheat_launch_derivative;
mod cheat_loadability;
mod cheat_pack_preview;
mod cheat_provenance;
mod cheat_provider;
pub use cheat_provenance::{
    CheatApplicabilityEvidence, CheatApplicabilityKind, CheatNormalizationStatus,
    CheatRecordProvenance, CheatSourceKind, CheatSourceQuality, cheat_evidence_source_count,
    order_cheat_provenance,
};
mod cheat_reconciliation_plan;
mod cheat_rollback;
mod cheat_rollback_result;
mod cheat_route;
mod cheat_source_registry;
mod cheat_sources;
mod cheatbase;
mod cht_document;
mod classic_game_genie;
mod destination_safety;
mod dolphin_cheat_catalogue;
mod dolphin_code;
mod dolphin_dedup;
mod dolphin_gecko_install_plan;
mod dolphin_gecko_provider;
mod dolphin_local;
mod dolphin_onframe_install_plan;
mod dolphin_onframe_source;
mod dolphin_texture_mod;
mod dolphin_texture_pack;
mod duckstation_cheat;
mod duckstation_disc_authority;
mod duckstation_firmware;
pub(crate) mod duckstation_local;
pub(crate) mod duckstation_native;
mod duckstation_native_history;
pub(crate) mod emulator_profile_memory;
mod emulator_request_bridge;
mod fbneo_cheat;
mod flycast_cheats;
pub mod flycast_install;
mod flycast_local;
mod fuse_local;
mod gamecube_wii_ar_decrypt;
mod gamehacking_browser_import;
mod gamehacking_catalogue;
mod gamehacking_gamecube_install_plan;
mod gamehacking_gamecube_provider;
mod gamehacking_provider;
mod gamehacking_shared;
mod gamehacking_wii_provider;
mod gecko_document;
pub(crate) mod hatari_local;
mod import_safety;
mod local_cheat_install;
mod local_cheat_install_dolphin;
mod local_cheat_install_pcsx2;
mod mame_cheat;
mod matching;
mod mednafen_cheat;
mod melonds_cheat;
mod melonds_install;
mod unreachable_install;
pub use melonds_install::{
    MelonDsInstallPreview, MelonDsInstallRequest, MelonDsInstallSource, apply_melonds_install,
    inspect_melonds_local_cheats, melonds_entry_installable, melonds_install_attention,
    preview_melonds_install, select_melonds_cheat_profile,
};
mod melonds_local;
mod mesen_local;
mod mgba_cheats;
mod mgba_install;
pub use mgba_install::*;
mod mgba_local;
mod n64_gameshark;
mod openmsx_local;
mod pcengine_cd_firmware;
mod pcsx2;
mod pcsx2_firmware;
mod pcsx2_identity;
mod pcsx2_install_plan;
mod pcsx2_local;
mod pcsx2_pnach;
mod pcsx2_provider;
mod pcsx2_temp_cheat_readiness;
mod pcsx2_texture_pack;
mod ppsspp_cwcheat;
pub mod ppsspp_install;
pub(crate) mod ppsspp_local;
mod ppsspp_texture_pack;
mod ps2_codebreaker;
mod resolved_emulator_profile;
mod retrieval;
mod retroarch;
mod retroarch_bezel;
mod retroarch_cheat_guard;
mod retroarch_cheat_library;
mod retroarch_cheat_setup;
mod retroarch_inventory;
mod retroarch_materialization;
mod rmg_local;
mod rpcs3_activation;
mod rpcs3_local;
mod rpcs3_ordinary_mod;
mod rpcs3_patch;
pub use rpcs3_activation::*;
mod sameboy_local;
mod saturn_action_replay;
mod whdload_trainer;
mod whdload_trainer_discovery;
mod whdload_trainer_storage;
// ScummVM’s documented gameplay options stay separate from memory-write cheats.
mod known_discoveries;
mod launch_activation;
mod launch_memory;
mod scummvm_trainer;
mod shared_preview;
mod shared_transaction;
mod snes9x_cht;
mod snes9x_local;
mod staging_job;
mod stella_local;
mod three_ds_cheat;
mod tsugaru_local;
mod user_cheat_import;
mod user_exhibit;
mod vice_c64_cheat;
mod vice_local;
mod vita3k_local;
mod xemu_local;
mod xenia_install_plan;
mod xenia_local;
mod xenia_patch_document;
mod xenia_provider;
mod xroar_local;

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use azahar_local::{
    AZAHAR_MAX_3DSX_INSPECTION_BYTES, AZAHAR_MAX_CONFIG_BYTES, AzaharContentForm,
    AzaharDiscoveryRoots, AzaharEvidenceState, AzaharProfile, AzaharTitleIdentity,
    discover_azahar_executable, discover_azahar_executables, discover_azahar_profile,
    inspect_azahar_3dsx, inspect_azahar_content, parse_azahar_version,
};

use crate::{Database, PersistedArchive};

pub use crate::classic_poke_family::{
    POKE_MAX_EXPRESSION_BYTES, POKE_MAX_LINES, POKE_MAX_OPERATIONS, POKE_MAX_TITLE_BYTES,
    PokeAddress, PokeBank, PokeCheat, PokeCondition, PokeConflict, PokeConflictKind,
    PokeExpressionResult, PokeIssue, PokeMemorySpace, PokeOperation, PokeOriginalValue,
    PokeParseError, PokePlatform, PokePlatformSemantics, PokeProjectionRefusal,
    PokeRuntimeCapability, PokeRuntimeEmulator, PokeRuntimeProjection, PokeRuntimeSupport,
    PokeValue, find_poke_conflicts, manual_poke, normalize_zx_pok_family, parse_poke_expression,
    parse_simple_pokes, poke_apply_allowed, poke_identity_state, poke_platform_semantics,
    poke_runtime_capability, project_poke_runtime,
};

pub use crate::open_retro_cheat_providers::{
    LIBRETRO_CHEAT_URL, OpenCheatProvider, OpenCheatProviderMode, OpenCheatTrustState,
    WHDLOAD_OPTIONS_URL, WhdloadCustomOption, ZXDB_URL, ZxPokError, ZxPokOperation, ZxPokTrainer,
    normalize_zx_pok, open_cheat_provider_catalogue, parse_whdload_custom_options, parse_zx_pok,
};
pub use action_replay::{
    CheatAdapterProjection, CheatCodeDecodeResult, CheatCodeEncoding, CheatCodeFormat,
    CheatDecoderProvenance, CheatDetection, CheatInstruction, CheatTargetPlatform,
    CheatValidationIssue, decode_action_replay, decode_ds_action_replay,
    decode_gamecube_action_replay, decode_gba_action_replay, decode_ps2_action_replay,
    detect_action_replay_format, project_action_replay, refuse_encrypted_action_replay,
};
pub use adapter::{
    AdapterCapabilities, AdapterId, AdapterIdentityEvidence, DiscoveryConfidence, EmulatorAdapter,
    HypotheticalDestination, InstallationCandidate,
};
pub use amiga_whdload_local::{
    AMIGA_MAX_CONFIG_BYTES, AMIGA_MAX_PROFILES, AMIGA_MAX_SAVE_STATE_CANDIDATES, AmigaConfig,
    AmigaEmulatorKind, AmigaExecutable, AmigaGameInspection, AmigaGameMapping, AmigaGameRequest,
    AmigaHdfInspection, AmigaHdfPartitionInspection, AmigaHealth, AmigaInstallationType,
    AmigaKickstart, AmigaKickstartState, AmigaMachineProfile, AmigaProfile, AmigaProfileDiscovery,
    AmigaProfileDiscoveryRoots, AmigaProfileScope, AmigaSlaveCandidate, AmigaWarning,
    AmigaWarningKind, PLACE_UNAVAILABLE, SearchPathForTest, chosen_program_problem,
    discover_amiga_profiles, inspect_amiga_hdf, inspect_amiga_whdload_game, parse_amiga_version,
    search_path_for_test,
};
pub use bsfree::{
    BSFREE_DATABASE_FILE, BSFREE_DATABASE_URL, BSFREE_DOWNLOAD_HOST, BSFREE_EXPECTED_SHA256,
    BSFREE_EXPECTED_SIZE_BYTES, BSFREE_MAX_DATABASE_BYTES, BSFREE_PROVIDER_FORMAT_VERSION,
    BSFREE_PROVIDER_ID, BSFREE_UPSTREAM_PROJECT, BsFreeActivationResult, BsFreeAttribution,
    BsFreeCatalogue, BsFreeCheat, BsFreeCounts, BsFreeDevice, BsFreeDeviceSummary,
    BsFreeDownloadOptions, BsFreeError, BsFreeErrorKind, BsFreeGame, BsFreeGameSearchRequest,
    BsFreeGameSearchResult, BsFreeNamedRow, BsFreePaths, BsFreeSourceStatus, BsFreeSystem,
    BsFreeSystemSummary, BsFreeValidation, bsfree_attribution, bsfree_device_mapping,
    bsfree_licence, bsfree_platform_mapping, bsfree_provenance, bsfree_provider_identity,
    default_bsfree_source_root, download_bsfree_database, import_local_bsfree_database,
    inspect_bsfree_source, remove_local_bsfree_source, set_bsfree_enabled,
    validate_bsfree_database, validate_installed_bsfree_source,
};
pub use bsfree_gamecube::{
    BSFREE_GAMECUBE_PROVIDER_LABEL, BsFreeDedupFinding, BsFreeDedupFindingKind,
    BsFreeGameCubeArDecryption, BsFreeGameCubeCheat, BsFreeGameCubeCheatSelection,
    BsFreeGameCubeCodeFormat, BsFreeGameCubeError, BsFreeGameCubeErrorKind,
    BsFreeGameCubeInstallPreview, BsFreeGameCubeInstallPreviewRequest, BsFreeGameCubeMatch,
    BsFreeGameCubeSearchOutcome, BsFreeGameCubeSearchStatus, BsFreeGameCubeSelectionEntry,
    BsFreeStagedGameCubeInstall, analyze_bsfree_gamecube_duplicates, bsfree_cheat_as_gamehacking,
    bsfree_dolphin_code_name, bsfree_gamecube_cheats, bsfree_gamecube_load_confirmed,
    bsfree_gamecube_match, bsfree_gamecube_search, build_bsfree_gamecube_install_preview,
    classify_bsfree_gamecube_cheat, classify_bsfree_gamecube_cheat_with_provenance,
    stage_bsfree_gamecube_install,
};
pub use bsfree_wii::{
    BSFREE_WII_PROVIDER_LABEL, BsFreeStagedWiiInstall, BsFreeWiiCheat, BsFreeWiiCheatSelection,
    BsFreeWiiCodeFormat, BsFreeWiiDedupFinding, BsFreeWiiDedupFindingKind, BsFreeWiiError,
    BsFreeWiiErrorKind, BsFreeWiiInstallPreview, BsFreeWiiInstallPreviewRequest, BsFreeWiiMatch,
    BsFreeWiiSearchOutcome, BsFreeWiiSearchStatus, BsFreeWiiSelectionEntry,
    analyze_bsfree_wii_duplicates, bsfree_cheat_as_wii, bsfree_dolphin_wii_code_name,
    bsfree_wii_cheats, bsfree_wii_load_confirmed, bsfree_wii_match, bsfree_wii_search,
    build_bsfree_wii_install_preview, classify_bsfree_wii_cheat, stage_bsfree_wii_install,
};
pub use cemu_graphic_pack::{
    CEMU_GRAPHIC_PACK_MAX_FILES, CEMU_GRAPHIC_PACK_MAX_RULES_BYTES,
    CEMU_GRAPHIC_PACK_MAX_TOTAL_BYTES, CEMU_GRAPHIC_PACK_SOURCE_MODE, CemuGraphicPackApplyResult,
    CemuGraphicPackArchiveInspection, CemuGraphicPackError, CemuGraphicPackErrorKind,
    CemuGraphicPackInspection, CemuGraphicPackPlan, apply_cemu_graphic_pack,
    build_cemu_graphic_pack_plan, build_cemu_graphic_pack_transaction_plan,
    cemu_graphic_packs_root, inspect_cemu_graphic_pack, inspect_cemu_graphic_pack_zip,
    preview_cemu_graphic_pack_rollback, rollback_cemu_graphic_pack, verified_cemu_title_id,
};
pub use cemu_local::{
    CEMU_MAX_CONFIG_BYTES, CEMU_MAX_META_XML_BYTES, CEMU_MAX_PROFILES, CemuConfigInspection,
    CemuContentForm, CemuContentSupport, CemuDiscoveryError, CemuExecutable, CemuExtractedLayout,
    CemuInstallationType, CemuKeysEvidence, CemuKeysState, CemuLaunchBlocker,
    CemuLaunchBlockerKind, CemuLayoutError, CemuLayoutErrorKind, CemuMlcEvidence, CemuMlcState,
    CemuNativeLaunchBinding, CemuProfile, CemuProfileDiscovery, CemuProfileDiscoveryRoots,
    CemuTitleIdentity, CemuTitleKind, classify_title_kind, config_path as cemu_config_path,
    discover_cemu_profiles, extract_title_identity, form_for_path as cemu_form_for_path,
    inspect_config as cemu_inspect_config, inspect_extracted_layout,
    keys_evidence as cemu_keys_evidence, parse_cemu_version, resolve_cemu_native_launch_binding,
};
pub use cheat_applicability::{
    CheatApplicabilityFinding, CheatApplicabilityFindingKind, CheatApplicabilityInput,
    CheatApplicabilityIssue, CheatApplicabilityMatch, CheatApplicabilityPresentation,
    CheatApplicabilityReport, CheatApplicabilityState, CheatApplicabilitySupport,
    CheatGameAssociation, CheatIdentityRequirement, CheatParseEvidence, CheatReleaseEvidence,
    CheatSelectedGame, CheatSupportState, assess_cheat_applicability,
};
pub use cheat_behaviour::{
    CheatBehaviour, CheatQuestion, CheatSupport, CodeFormat, CodeKind, OffBehaviour, OffMethod,
    ProbeAnswer, REVERSAL_NOTE, cheat_behaviour,
};
pub use cheat_cache_maintenance::{
    CHEAT_CACHE_MAINTENANCE_SCHEMA_VERSION, CachePruneDisposition, CachePruneEntryKind,
    CachePruneEntryStatus, CachePruneExecutionEntry, CachePruneExecutionResult,
    CachePruneExecutionStatus, CachePrunePlan, CachePrunePlanEntry, CachePrunePolicy,
    CachePruneReason, DEFAULT_ABANDONED_STAGING_MIN_AGE_SECONDS,
    MINIMUM_ABANDONED_STAGING_AGE_SECONDS, SnapshotInventoryEntry, SnapshotInventoryReport,
    SnapshotPinResult, SnapshotPinStatus, SnapshotVerificationFinding, SnapshotVerificationReport,
    SnapshotVerificationState, execute_retroarch_cheat_cache_prune,
    inventory_retroarch_cheat_snapshots, plan_retroarch_cheat_cache_prune,
    set_retroarch_cheat_snapshot_pin, verify_retroarch_cheat_snapshots,
};
pub use cheat_candidates::{
    CheatCandidate, CheatCandidateArchive, CheatCandidateClassification, CheatCandidateEvidence,
    CheatCandidateEvidenceKind, CheatCandidateList, CheatCandidateOptions,
    MAX_CHEAT_CANDIDATE_EVIDENCE, MAX_CHEAT_CANDIDATE_RECORDS_SCANNED, MAX_CHEAT_CANDIDATES,
    build_cheat_candidates,
};
pub use cheat_catalogue::{
    CHEAT_CATALOGUE_FORMAT_VERSION, CatalogueDiagnostic, CatalogueEntryExclusionKind,
    CatalogueExcludedEntry, CatalogueIndexState, CheatAvailabilityEntry, CheatAvailabilityReport,
    CheatAvailabilitySummary, CheatCatalogueFormat, CheatCatalogueSnapshot, CheatCatalogueSource,
    CheatDefinition, CheatGameMatch, CheatGameRecord, CheatInstalledState, CheatMatchCandidate,
    CheatMatchConfidence, CheatMatchEvidence, CheatStagingAction, CheatStagingPlan,
    JsonManifestSource, MAX_CATALOGUE_EXCLUDED_ENTRIES, MAX_CATALOGUE_EXCLUSION_EXAMPLES,
    NO_INSTALLABLE_CHEATS_REASON, NO_USABLE_CHEAT_CODES_LABEL, RetroarchChtDirectorySource,
    build_cheat_availability_report, cheat_destination_file_name, installable_content_hash,
    load_cheat_catalogue_snapshot, match_cheat_game_record, matching_excluded_entry,
    render_installable_cheat_document,
};
pub use cheat_compatibility::{
    CheatCompatibilityEntry, CheatCompatibilityOperation, CheatCompatibilityReport, CheatCondition,
    CheatConflict, CheatConflictKind, CheatConflictSeverity, CheatMasterCodeRequirement,
    CheatMemoryRange, CheatRevisionEvidence, CheatStackReadiness, analyze_cheat_stack,
};
pub use cheat_conversion::{
    CheatConversionMismatchReason, CheatConversionPlan, CheatConversionRequest,
    CheatConversionVerification, verify_conversion,
};
pub use cheat_coverage::{
    CHEAT_PROVIDER_COVERAGE_FORMAT_VERSION, CheatCoverageEntry, CheatCoverageSummary,
    CheatProviderCoverageReport, CoverageGameIdentity, CoverageProvider, CoverageRejection,
    CoverageRejectionCategory, DolphinCodeFormat, ProviderCoverageProvenance,
    build_cheat_provider_coverage_report, classify_dolphin_code_section,
};
pub use cheat_history::{
    CHEAT_HISTORY_RESULT_SCHEMA_VERSION, CheatBackupAssessment, CheatDestinationAssessment,
    CheatHistoryEntry, CheatHistoryOptions, CheatHistoryReport, CheatHistoryWarning,
    CheatInspectionPath, CheatJournalInspection, CheatJournalInspectionError,
    CheatRollbackAvailability, CheatRollbackJournalMatch, discover_cheat_history,
    inspect_cheat_install_journal,
};
pub use cheat_install_plan::{
    CheatDestinationNameSource, CheatDestinationRequest, CheatInstallPlanError,
    CheatInstallPlanErrorKind, CheatInstallPreview, CheatInstallPreviewRequest,
    CheatPlatformDirectorySource, CheatSelection, CheatSelectionEntry, GENERATED_FILE_PROVENANCE,
    LoadedCandidate, MAX_CANDIDATE_FILE_BYTES, MAX_GENERATED_FILE_BYTES,
    MAX_PLATFORM_DIRECTORY_CANDIDATES, ResolvedCheatDestination, RetroArchCheatMigrationPreview,
    RetroArchCheatMigrationStatus, StagedCheatFile, build_cheat_install_preview,
    load_candidate_document, match_strength_for_candidate, preview_retroarch_cheat_migration,
    resolve_cheat_destination, stage_generated_cheat_file,
};
pub use cheat_install_result::{
    CHEAT_INSTALL_RUN_SCHEMA_VERSION, CheatInstallEntryResult, CheatInstallEntrySettlement,
    CheatInstallOutcome, CheatInstallPath, CheatInstallRun, CheatInstallRunSchemaError,
    CheatInstallRunStatus, CheatInstallSummary, PreviousDestinationState, parse_cheat_install_run,
    plan_cheat_install_entries, plan_cheat_install_entry, plan_cheat_install_run,
};
pub use cheat_installer::{
    CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME, CHEAT_INSTALL_RUNS_DIRECTORY_NAME, CheatInstallOptions,
    CheatInstallRunOutcome, JOURNAL_UNAVAILABLE_REASON, JOURNAL_UPDATE_FAILED_REASON,
    execute_cheat_install_run,
};
pub use cheat_ir::{
    CheatApplicability, CheatConversionPreview, CheatDocument, CheatDuplicateKind,
    CheatEvidenceQuality, CheatIssue, CheatOperation, CheatPlatform, CheatReconciliationEntry,
    CheatReconciliationGroup, CheatReconciliationOutcome, CheatReconciliationResult,
    CheatRelationship, CheatSourceFieldEvidence, CheatSourceFormat, CheatTargetFormat,
    ConversionCapability, DsActionReplayClassification, DsActionReplayUnsupported,
    DsActionReplayUnsupportedKind, OperationConversionStatus, TargetCapability,
    assess_document_conversion, convert_cheat_document, dolphin_line_to_ir,
    dolphin_on_frame_line_to_ir, ds_action_replay_line_to_ir, encode_ds_action_replay_operation,
    encode_operation, export_conversion_preview, parse_ds_action_replay_document, pnach_line_to_ir,
    reconcile_cheats_for_game, supported_targets_for,
};
pub use cheat_journey::{
    CheatJourneyApplyApproval, CheatJourneyApplyOptions, CheatJourneyApplyResult,
    CheatJourneyCandidate, CheatJourneyCandidateList, CheatJourneyDestinationFingerprint,
    CheatJourneyDiscovery, CheatJourneyError, CheatJourneyErrorKind, CheatJourneyGameIdentity,
    CheatJourneyIdentityEvidence, CheatJourneyIdentityEvidenceKind, CheatJourneyIdentityState,
    CheatJourneyPreview, CheatJourneyPreviewAction, CheatJourneySelection,
    CheatJourneyUndoConfirmation, CheatJourneyUndoOptions, CheatJourneyUndoPreview,
    apply_cheat_journey, discover_cheat_journey, preview_cheat_journey, preview_cheat_journey_undo,
    select_cheat_journey_candidate, undo_cheat_journey,
};
pub use cheat_launch_derivative::{
    CheatDerivativeEntryRecord, CheatDerivativeError, CheatDerivativeInput, CheatLaunchDerivative,
    CheatLaunchDerivativeKind, CheatSourceReference, MAX_LAUNCH_DERIVATIVE_ENTRIES,
    is_safe_cheat_name_part, render_retroarch_selected_derivative, retroarch_cheat_basename,
};
pub use cheat_loadability::{
    CheatEnablementEvidence, CheatIdentityStrength, CheatInstalledFileCheck,
    CheatLoadPathConvention, CheatLoadabilityEvidence, CheatLoadabilityInput,
    CheatLoadabilityIssue, CheatLoadabilityReport, CheatLoadabilityState, CheatRestartRequirement,
    EmulatorProcessObservation, assess_cheat_loadability, cheat_restart_requirement,
    observe_emulator_process, parse_config_bool, read_config_bool, verify_installed_cheat_file,
};
pub use cheat_pack_preview::{
    CheatPackAction, CheatPackAssociation, CheatPackCatalogueGame, CheatPackDiagnostic,
    CheatPackFile, CheatPackFileState, CheatPackGame, CheatPackGameMatch,
    CheatPackIdentityRequirement, CheatPackLimits, CheatPackLogicalCheat, CheatPackMatchStrength,
    CheatPackObservation, CheatPackPreview, CheatPackTotals, plan_cheat_pack_preview,
    preview_cheat_pack,
};
pub use cheat_provider::{
    CheatProviderIdentity, CheatProviderLicence, CheatProviderLicenceStatus,
    CheatProviderProvenance, CheatProviderSourceState, DeviceFormatCompatibility,
    ImmutableSourceFingerprint, PageRequest, PlatformMappingStatus, ProviderDeviceMapping,
    ProviderGameMatchConfidence, ProviderPage, ProviderPlatformMapping, ProviderValidationResult,
    ProviderValidationStatus, ReadOnlyCheatCatalogue,
};
pub use cheat_reconciliation_plan::{
    CheatReviewChoice, ResolvedCheatApplyEligibility, ResolvedCheatDiagnostic, ResolvedCheatEntry,
    ResolvedCheatPlan, ResolvedCheatPlanDestination, ResolvedCheatPlanRequest,
    resolve_reviewed_cheat_plan,
};
pub use cheat_rollback::{
    CHEAT_ROLLBACK_RUNS_DIRECTORY_NAME, CheatRollbackOptions, CheatRollbackRunOutcome,
    execute_cheat_rollback_run,
};
pub use cheat_rollback_result::{
    CHEAT_ROLLBACK_RUN_SCHEMA_VERSION, CheatRollbackEntryResult, CheatRollbackOutcome,
    CheatRollbackRun, CheatRollbackRunSchemaError, CheatRollbackRunStatus, CheatRollbackSummary,
    parse_cheat_rollback_run,
};
pub use cheat_route::{
    ARCADE_PLATFORM_ID, CheatApplySupport, CheatRoute, CheatRouteBasis, CheatRouteDecision,
    CheatRouteRefusal, CheatRouteRequest, CheatRouteTarget, FBNEO_STANDALONE_CHEAT_ROUTE_HEADLINE,
    MAME_CHEAT_ROUTE_HEADLINE, RETROARCH_ROUTE_ID, canonical_cheat_platform, cheat_apply_support,
    native_cheat_format, route_cheat_install, standalone_display_name,
};
pub use cheat_source_registry::{
    CheatSourceCapabilities, CheatSourceEntry, CheatSourceHealth, CheatSourceRegistry,
    CheatSourceSpec, CheatSourcesConfig, PlatformOverrideEntry, PlatformParticipation,
    ProviderConfigEntry, ProviderPriorityOverride, UnresolvedPreference, UnresolvedPreferenceKind,
    build_default_registry, default_cheat_source_data_root, default_cheat_sources_config_path,
    load_cheat_sources_config_default, load_cheat_sources_config_from, probe_cheat_source_health,
    save_cheat_sources_config_default, save_cheat_sources_config_to,
};
pub use cheat_sources::{
    CHEAT_SOURCE_CONCURRENT_OPERATIONS_PER_PROVIDER, CHEAT_SOURCE_CONNECT_TIMEOUT_SECONDS,
    CHEAT_SOURCE_DEFAULT_DOWNLOAD_LIMIT, CHEAT_SOURCE_ENTRY_LIMIT,
    CHEAT_SOURCE_EXPANDED_SIZE_LIMIT, CHEAT_SOURCE_FILE_SIZE_LIMIT,
    CHEAT_SOURCE_IDLE_TIMEOUT_SECONDS, CHEAT_SOURCE_INACTIVE_STAGING_CLEANUP_LIMIT,
    CHEAT_SOURCE_MANIFEST_BYTES_LIMIT, CHEAT_SOURCE_NETWORK_CHUNK_BYTES,
    CHEAT_SOURCE_OVERALL_TIMEOUT_SECONDS, CHEAT_SOURCE_PATH_BYTES_LIMIT,
    CHEAT_SOURCE_PROGRESS_EVENT_LIMIT, CHEAT_SOURCE_REDIRECT_LIMIT,
    CHEAT_SOURCE_RESULT_SCHEMA_VERSION, CHEAT_SOURCE_RETAINED_SNAPSHOTS_MINIMUM,
    CHEAT_SOURCE_RETRY_AFTER_LIMIT_SECONDS, CHEAT_SOURCE_RETRY_ATTEMPTS,
    CHEAT_SOURCE_RETRY_DELAY_SECONDS, CHEAT_SOURCE_STAGING_FILES_PER_PROVIDER,
    CheatCatalogueStatus, CheatSourceCacheMetadata, CheatSourceCancellation, CheatSourceDefinition,
    CheatSourceError, CheatSourceErrorStage, CheatSourceExclusionExample, CheatSourceExclusionKind,
    CheatSourceFetchOptions, CheatSourceFetchResult, CheatSourceFetchStatus, CheatSourceFreshness,
    CheatSourceHttpResponse, CheatSourceInspection, CheatSourceList, CheatSourceListEntry,
    CheatSourceManifest, CheatSourceManifestFile, CheatSourceProgress, CheatSourceProgressPhase,
    CheatSourceProgressReporter, CheatSourceSetupContext, CheatSourceTransferContext,
    CheatSourceTransport, HttpsCheatSourceTransport, default_cheat_source_cache_root,
    fetch_retroarch_cheat_source, inspect_retroarch_cheat_source,
    inspect_retroarch_cheat_source_snapshot, list_retroarch_cheat_sources,
    trusted_retroarch_cheat_sources,
};
pub use cheatbase::{
    CHEATBASE_CHEAT_COVERAGE_PLATFORM, CHEATBASE_CHEAT_DEVICE_FORMAT, CHEATBASE_DATABASE_FILE,
    CHEATBASE_DATABASE_URL, CHEATBASE_DOWNLOAD_HOST, CHEATBASE_EXPECTED_SHA256,
    CHEATBASE_EXPECTED_SIZE_BYTES, CHEATBASE_MAX_DATABASE_BYTES, CHEATBASE_PROVIDER_FORMAT_VERSION,
    CHEATBASE_PROVIDER_ID, CHEATBASE_UPSTREAM_COMMIT, CHEATBASE_UPSTREAM_PROJECT,
    CheatBaseActivationResult, CheatBaseAttribution, CheatBaseCatalogue, CheatBaseCheat,
    CheatBaseCounts, CheatBaseDevice, CheatBaseDeviceSummary, CheatBaseDownloadOptions,
    CheatBaseError, CheatBaseErrorKind, CheatBaseGame, CheatBaseGameSearchRequest,
    CheatBaseGameSearchResult, CheatBaseHashAlgorithm, CheatBaseIdentityLookup, CheatBasePaths,
    CheatBaseSourceStatus, CheatBaseSystem, CheatBaseValidation, cheatbase_attribution,
    cheatbase_device_mapping, cheatbase_licence, cheatbase_platform_mapping, cheatbase_provenance,
    cheatbase_provider_identity, default_cheatbase_source_root, download_cheatbase_database,
    import_local_cheatbase_database, inspect_cheatbase_source, remove_local_cheatbase_source,
    set_cheatbase_enabled, validate_cheatbase_database, validate_installed_cheatbase_source,
};
pub use cht_document::{
    ChtDocument, ChtDocumentWarning, ChtDocumentWarningKind, ChtEntry, ChtEntryWarning,
    ChtEntryWarningKind, ChtInstallEntry, ChtParseError, ChtParseErrorKind, MAX_CHT_CODE_BYTES,
    MAX_CHT_CODE_LINES, MAX_CHT_DOCUMENT_WARNINGS, MAX_CHT_ENTRIES, MAX_CHT_ENTRY_WARNINGS,
    MAX_CHT_EXTRA_FIELDS_PER_ENTRY, MAX_CHT_FIELD_BYTES, MAX_CHT_FILE_BYTES, MAX_CHT_GLOBAL_FIELDS,
    MAX_CHT_LINE_BYTES, MAX_CHT_PRESERVED_COMMENTS, parse_cht_bytes, parse_cht_text,
    render_cht_file,
};
pub use classic_game_genie::{
    ClassicCheatFormat, GameGenieDecodeResult, GameGenieDecodeStatus, GameGenieDetection,
    GameGenieInstruction, GameGenieIssue, GameGeniePlatform, GameGenieProvenance,
    GameGenieRevisionEvidence, GameGenieRevisionSafety, decode_classic_game_genie,
    detect_classic_game_genie, game_genie_to_document,
};
pub use destination_safety::{
    DestinationRootState, DestinationSafetyAssessment, DestinationSafetyError,
    DestinationSafetyFailureReason, DestinationState, InspectedParent, InspectedParentState,
    SafeDestination, ValidatedDestinationRoot, assess_destination, construct_safe_destination,
    inspect_safe_destination, validate_destination_root,
};
pub use dolphin_cheat_catalogue::{
    DOLPHIN_CATALOGUE_ATTRIBUTION, DOLPHIN_CATALOGUE_LICENSE, DOLPHIN_CATALOGUE_MAX_DOWNLOAD_BYTES,
    DOLPHIN_CATALOGUE_PROVIDER_ID, DOLPHIN_CATALOGUE_REPOSITORY, DOLPHIN_CATALOGUE_SCHEMA_VERSION,
    DolphinCatalogue, DolphinCatalogueCode, DolphinCatalogueError, DolphinCatalogueErrorKind,
    DolphinCatalogueFetchOptions, DolphinCatalogueFetchResult, DolphinCatalogueGame,
    DolphinCatalogueLoad, DolphinCatalogueLookup, DolphinCatalogueMetadata,
    DolphinCatalogueUpdateCheck, DolphinCatalogueUpdateState, DolphinGeckoLookupResult,
    check_dolphin_catalogue_update, check_dolphin_catalogue_update_with_transport,
    default_dolphin_catalogue_cache_root, fetch_dolphin_catalogue,
    fetch_dolphin_catalogue_with_transport, gecko_provider_result_from_catalogue_entry,
    load_dolphin_catalogue, load_dolphin_catalogue_update_state, lookup_dolphin_catalogue,
    rebuild_dolphin_catalogue_index_with_transport, remove_dolphin_catalogue,
    resolve_dolphin_gecko_lookup,
};
pub use dolphin_dedup::{
    DolphinCheat, DolphinDedupFinding, DolphinDedupFindingKind, analyze_dolphin_duplicates,
};
pub use dolphin_gecko_install_plan::{
    DolphinCandidate, DolphinCandidateBlockedReason, DolphinCandidateEvidence,
    DolphinCandidateOutcome, DolphinCodeSelection, DolphinCodeSelectionEntry,
    DolphinInstallPlanError, DolphinInstallPlanErrorKind, DolphinInstallPreview,
    DolphinInstallPreviewRequest, DolphinProviderCodeSelection, DolphinProviderCodeSelectionEntry,
    GENERATED_INI_PROVENANCE, LoadedDolphinDestination, LoadedDolphinIni, MAX_DOLPHIN_INI_BYTES,
    MAX_GENERATED_INI_BYTES, StagedDolphinIni, build_dolphin_candidate,
    build_dolphin_install_preview, load_dolphin_destination, load_dolphin_ini, stage_dolphin_ini,
    stage_dolphin_provider_ini,
};
pub use dolphin_gecko_provider::{
    DOLPHIN_UPSTREAM_ATTRIBUTION, DOLPHIN_UPSTREAM_LICENSE, DOLPHIN_UPSTREAM_PROVIDER_ID,
    DOLPHIN_UPSTREAM_PROVIDER_NAME, DOLPHIN_UPSTREAM_REPOSITORY, DolphinUpstreamGeckoProvider,
    GECKO_PROVIDER_CACHE_FRESH_SECONDS, GECKO_PROVIDER_MAX_RESPONSE_BYTES,
    GECKO_PROVIDER_MIN_REFRESH_SECONDS, GECKO_PROVIDER_TIMEOUT_SECONDS, GeckoApplicabilityDecision,
    GeckoCodeProvider, GeckoProviderEntry, GeckoProviderError, GeckoProviderErrorKind,
    GeckoProviderFetchError, GeckoProviderFetchErrorKind, GeckoProviderFetchOptions,
    GeckoProviderFetchResult, GeckoProviderFetchStatus, GeckoProviderQuery, GeckoProviderResult,
    GeckoRegion, GeckoRevisionApplicability, default_gecko_provider_cache_root,
    fetch_dolphin_upstream_gecko, fetch_dolphin_upstream_gecko_with_transport,
    peek_cached_gecko_result, region_for_game_id, revision_applicability,
};
pub use dolphin_local::{
    DOLPHIN_LOCAL_MAX_CONFIG_BYTES, DOLPHIN_LOCAL_MAX_SAVE_CANDIDATES,
    DOLPHIN_LOCAL_MAX_TEXTURE_DEPTH, DOLPHIN_LOCAL_MAX_TEXTURE_FILES, DOLPHIN_MAX_ENTRIES_VISITED,
    DOLPHIN_MAX_GAME_INI_BYTES, DOLPHIN_MAX_GAME_INI_FILES, DOLPHIN_MAX_LINE_BYTES,
    DOLPHIN_MAX_LINES_PER_FILE, DOLPHIN_MAX_PROFILES, DOLPHIN_MAX_TOTAL_GAME_INI_BYTES,
    DolphinCheatInspection, DolphinCheatInventory, DolphinCodeKind, DolphinCommandLine,
    DolphinConfigInspection, DolphinDirectoryIdentity, DolphinDiscContext, DolphinDiscFormat,
    DolphinDiscoveryError, DolphinExecutable, DolphinGameIdMapping, DolphinGameIniFile,
    DolphinGameIniInventory, DolphinGameInspection, DolphinGameRequest,
    DolphinGameSettingsInspection, DolphinHealth, DolphinInspectionError, DolphinInspectionWarning,
    DolphinInspectionWarningKind, DolphinInstallationType, DolphinLaunchBlocker,
    DolphinLaunchBlockerKind, DolphinLocalDiscoveryRoots, DolphinLocalInstallationType,
    DolphinLocalProfile, DolphinLocalProfileDiscovery, DolphinMatchResult, DolphinMatchState,
    DolphinNativeLaunchBinding, DolphinPlayCopyFolders, DolphinProfile, DolphinProfileBlocker,
    DolphinProfileBlockerKind, DolphinProfileDiscovery, DolphinProfileDiscoveryRoots,
    DolphinProfileScope, DolphinSaveInventory, DolphinSettings, DolphinSettingsDirectoryState,
    DolphinTargetPlatform, DolphinTextureInventory, DolphinUserDirectoryMode,
    discover_dolphin_local_profiles, discover_dolphin_profiles, dolphin_appimages_started_so_far,
    dolphin_user_path, inspect_dolphin_local_game, inspect_dolphin_profile,
    inspect_dolphin_profile_with_activation, match_dolphin_inventory, parse_dolphin_version,
    resolve_dolphin_each_copy, resolve_dolphin_native_launch_binding, select_dolphin_profile,
};
pub use dolphin_onframe_install_plan::{
    DolphinOnFrameInstallPlan, DolphinOnFrameInstallPlanError, DolphinOnFrameInstallPreview,
    DolphinOnFrameInstallPreviewRequest, DolphinOnFrameInstallRequest, DolphinOnFrameInstallStatus,
    StagedDolphinOnFrameIni, build_dolphin_onframe_install_preview, plan_dolphin_onframe_install,
    stage_dolphin_onframe_install,
};
pub use dolphin_onframe_source::{
    DolphinOnFrameBinding, DolphinOnFrameCandidate, DolphinOnFrameSourceError,
    bind_dolphin_onframe_candidate, discover_dolphin_onframe_candidates,
};
pub use dolphin_texture_mod::{
    DOLPHIN_TEXTURE_MOD_SOURCE_MODE, DolphinTextureModError, DolphinTextureModErrorKind,
    DolphinTextureModIdentity, DolphinTextureModPlan, DolphinTextureModPreviewRequest,
    DolphinTextureModSource, build_dolphin_texture_mod_preview,
    dolphin_texture_mod_destination_root, validate_dolphin_texture_source,
    verified_dolphin_texture_identity,
};
pub use dolphin_texture_pack::{
    DOLPHIN_TEXTURE_ARCHIVE_STAGING_PREFIX, DOLPHIN_TEXTURE_PACK_MANIFEST_FORMAT,
    DOLPHIN_TEXTURE_PACK_MAX_MANIFEST_BYTES, DOLPHIN_TEXTURE_PACK_SOURCE_MODE,
    DolphinTexturePackApplyResult, DolphinTexturePackArchivePreview,
    DolphinTexturePackBuildPreview, DolphinTexturePackBuildRequest, DolphinTexturePackFile,
    DolphinTexturePackManifest, DolphinTexturePackPlan, DolphinTexturePackPreviewRequest,
    DolphinTexturePackRejectedFile, DolphinTexturePackStaging, build_dolphin_texture_pack_manifest,
    build_dolphin_texture_pack_preview, build_dolphin_texture_pack_transaction_plan,
    describe_missing_texture_pack_source, execute_dolphin_texture_pack_apply,
    inspect_dolphin_texture_pack_zip, inspect_dolphin_texture_pack_zip_in,
    relocate_dolphin_texture_pack_manifest, validate_dolphin_texture_pack_manifest,
};
pub use duckstation_cheat::{
    DUCKSTATION_CHEAT_MAX_BYTES, DUCKSTATION_CHEAT_MAX_LINES, DuckStationCheatApplyPlan,
    DuckStationCheatApplyRequest, DuckStationCheatCode, DuckStationCheatEntry,
    DuckStationCheatFile, DuckStationCheatParseIssue, DuckStationCheatParseResult,
    DuckStationCheatState, DuckStationEnablement, DuckStationIdentity, DuckStationLoadabilityFacts,
    apply_duckstation_cheat_plan, build_duckstation_cheat_apply_plan,
    duckstation_loadability_facts, merge_duckstation_cheat, parse_duckstation_cheat_file,
    remove_duckstation_cheat, render_duckstation_cheat_file, update_duckstation_enablement,
};
pub use duckstation_disc_authority::{
    DiscAuthority, DiscCountAuthority, DiscOpinion, DiscQuery, DiscTopologyProof,
    DuckStationDatabaseAuthority, DuckStationGameDatabase, MissingDiscProof, TrustedDatAuthority,
    prove_disc_topology,
};
pub use duckstation_firmware::{
    DuckStationBiosVerificationOutcome, DuckStationGameInspectionWithFirmware, DuckStationRegion,
    DuckStationVerifiedBios, inspect_duckstation_game_with_firmware_evidence,
    resolve_duckstation_bios,
};
pub use duckstation_local::{
    DUCKSTATION_MAX_CHEAT_BYTES, DUCKSTATION_MAX_CONFIG_BYTES, DUCKSTATION_MAX_DIRECTORY_ENTRIES,
    DUCKSTATION_MAX_PATCH_BYTES, DUCKSTATION_MAX_PLAYLIST_BYTES, DUCKSTATION_MAX_PLAYLIST_ENTRIES,
    DUCKSTATION_MAX_PROFILES, DUCKSTATION_MAX_SAVE_STATE_CANDIDATES, DUCKSTATION_MAX_TEXTURE_DEPTH,
    DUCKSTATION_MAX_TEXTURE_FILES, DuckStationBiosInventory, DuckStationBiosState,
    DuckStationCheatInventory, DuckStationConfigInspection, DuckStationDiscContext,
    DuckStationDiscoveryError, DuckStationExecutable, DuckStationGameInspection,
    DuckStationGameRequest, DuckStationHealth, DuckStationInstallationType,
    DuckStationLaunchBlocker, DuckStationLaunchBlockerKind, DuckStationMemoryCardInventory,
    DuckStationNativeLaunchBinding, DuckStationPatchInventory, DuckStationPlaylistInventory,
    DuckStationProfile, DuckStationProfileDiscovery, DuckStationProfileDiscoveryRoots,
    DuckStationSaveStateInventory, DuckStationSerialMapping, DuckStationSettings,
    DuckStationTextureInventory, DuckStationUserDirectoryMode, DuckStationWarning,
    DuckStationWarningKind, discover_duckstation_profiles, duckstation_portable_roots,
    inspect_duckstation_game, inspect_duckstation_playlist, normalize_duckstation_ps1_serial,
    parse_duckstation_version, resolve_duckstation_native_launch_binding,
};
pub use duckstation_native::{
    DuckStationBatchConflict, DuckStationDiscTopology, DuckStationFolders,
    DuckStationNativeApplyFailure, DuckStationNativeApplyOptions, DuckStationNativeBatchCheat,
    DuckStationNativeCheat, DuckStationNativeFileReceipt, DuckStationNativeOperation,
    DuckStationNativePlan, DuckStationNativePreview, DuckStationNativeReceipt,
    DuckStationNativeRefusal, DuckStationNativeRequest, DuckStationNativeUndoPreview,
    DuckStationNativeWarning, EnableCheatsChange, apply_duckstation_native_plan,
    duckstation_disc_topology_from_media_sets, duckstation_native_batch_from_catalogue,
    duckstation_native_section_digest, plan_duckstation_native, preview_duckstation_native_undo,
    read_duckstation_native_receipt, resolve_duckstation_folders,
    resolve_duckstation_memory_cards_folder, undo_duckstation_native,
};
pub use duckstation_native_history::{
    DUCKSTATION_NATIVE_SOURCE_MODE, GroupedHistoryRow, NativeGroupState, NativeHistoryGroup,
    discover_duckstation_native_receipts, group_shared_history,
};
pub use emulator_profile_memory::{
    EmulatorProfileCandidate, EmulatorProfileSelectReason, EmulatorProfileSelection,
    RememberedEmulatorProfile, default_emulator_profile_memory_path, forget_emulator_profile_at,
    forget_emulator_profile_default, load_remembered_emulator_profiles_default,
    load_remembered_emulator_profiles_from, remember_emulator_profile_default,
    remember_emulator_profile_to, remembered_profile_for, select_emulator_profile,
};
pub use emulator_request_bridge::{
    duckstation_request, inspect_duckstation_game_for_verified, inspect_ppsspp_game_for_verified,
    ppsspp_request,
};
pub use fbneo_cheat::{
    FBNEO_MAX_CHEATS, FBNEO_MAX_FILE_BYTES, FBNEO_MAX_LINE_BYTES, FBNEO_MAX_LINES,
    FBNEO_MAX_OPERATIONS_PER_OPTION, FBNEO_MAX_OPTIONS_PER_CHEAT, FbneoCheatApplyOptions,
    FbneoCheatApplyPlan, FbneoCheatDestination, FbneoCheatEntry, FbneoCheatFile, FbneoCheatFormat,
    FbneoCheatIssue, FbneoCheatLoadabilityFacts, FbneoCheatOperation, FbneoCheatOption,
    FbneoCheatReadiness, FbneoCheatState, FbneoCheatTarget, apply_fbneo_cheat_plan,
    build_fbneo_cheat_apply_plan, fbneo_readiness, merge_fbneo_cheat_file, parse_fbneo_cheat_file,
    render_fbneo_cheat_file,
};
pub use flycast_cheats::{
    DreamcastCheatCode, DreamcastCheatIdentity, FLYCAST_CHEAT_MAX_BYTES, FLYCAST_CHEAT_MAX_ENTRIES,
    FLYCAST_CHEAT_MAX_LINE_BYTES, FLYCAST_CHEAT_MAX_LINES, FlycastCheatApplyOptions,
    FlycastCheatConflict, FlycastCheatConflictKind, FlycastCheatEntry, FlycastCheatError,
    FlycastCheatFile, FlycastCheatParseIssue, FlycastCheatPreview, FlycastCheatReadiness,
    FlycastCheatRequest, FlycastCheatSelection, FlycastCheatState, FlycastCheatType,
    apply_flycast_cheat_preview, build_flycast_cheat_preview, parse_flycast_cheat_file,
};
pub use flycast_local::{
    FLYCAST_APPIMAGE_DIRECTORIES, FLYCAST_MAX_CHEAT_BYTES, FLYCAST_MAX_CONFIG_BYTES,
    FLYCAST_MAX_DIRECTORY_ENTRIES, FLYCAST_MAX_PROFILES, FLYCAST_MAX_SAVE_CANDIDATES,
    FLYCAST_MAX_TEXTURE_DEPTH, FLYCAST_MAX_TEXTURE_FILES, FLYCAST_NOT_SET_UP,
    FlycastCheatInventory, FlycastConfigInspection, FlycastDiscContext, FlycastDiscoveryError,
    FlycastExecutable, FlycastGameInspection, FlycastGameKeyMapping, FlycastGameRequest,
    FlycastHealth, FlycastInstallationType, FlycastLaunchBlocker, FlycastLaunchBlockerKind,
    FlycastNativeLaunchBinding, FlycastPlatform, FlycastProfile, FlycastProfileDiscovery,
    FlycastProfileDiscoveryRoots, FlycastSaveStateInventory, FlycastSettings,
    FlycastSystemFileState, FlycastSystemHealth, FlycastTextureInventory, FlycastVmuInventory,
    FlycastWarning, FlycastWarningKind, discover_flycast_profiles, flycast_profile_dreamcast_bios,
    flycast_profile_dreamcast_bios_inputs, inspect_flycast_game, is_appimage_executable,
    parse_flycast_version, resolve_flycast_native_launch_binding,
};
pub use fuse_local::{
    FUSE_MAX_PROFILES, FUSE_NATIVE_BINARY_NAMES, FuseExecutable, FuseInstallationType,
    FuseLaunchBlocker, FuseLaunchBlockerKind, FuseNativeLaunchBinding, FuseProfile,
    FuseProfileDiscovery, FuseProfileDiscoveryRoots, discover_fuse_profiles,
    resolve_fuse_native_launch_binding,
};
pub use gamecube_wii_ar_decrypt::{
    GAMECUBE_AR_DECODER_VERSION, GameCubeArDecodeError, GameCubeArVerification, VerifiedGameCubeAr,
    decode_gamecube_ar,
};
pub use gamehacking_browser_import::{
    BROWSER_IMPORT_PARSER_SCHEMA_VERSION, BROWSER_IMPORT_PROVENANCE_SCHEMA_VERSION,
    BrowserImportDestination, BrowserImportError, BrowserImportErrorKind, BrowserImportKind,
    BrowserImportLocalIdentity, BrowserImportOutcome, BrowserImportPlan, BrowserImportPlatform,
    BrowserImportProvenance, BrowserImportRequest, BrowserImportSource, BrowserImportTextOrigin,
    BrowserLauncher, DesktopBrowserLauncher, ExistingBrowserImportCache,
    GAMEHACKING_BROWSER_IMPORT_BLOCKED_BODY, GAMEHACKING_BROWSER_IMPORT_BLOCKED_TITLE,
    MANUAL_BROWSER_IMPORT_SOURCE, MAX_BROWSER_IMPORT_BYTES, gamehacking_browser_launch_command,
    gamehacking_game_id_from_url, gamehacking_game_page_url, import_gamehacking_browser_content,
    open_gamehacking_url_in_browser, plan_gamehacking_browser_import,
    read_browser_import_provenance, sanitize_imported_html, validate_gamehacking_browser_url,
};
pub use gamehacking_gamecube_install_plan::{
    GameCubeCheatSelection, GameCubeCheatSelectionEntry, GameCubeGameHackingInstallPreview,
    GameCubeGameHackingInstallPreviewRequest, GameCubeInstallPlanError,
    GameCubeInstallPlanErrorKind, MANAGED_SECTION_NAME,
    MAX_GENERATED_INI_BYTES as GAMECUBE_GAMEHACKING_MAX_GENERATED_INI_BYTES, StagedGameCubeCheat,
    StagedGameCubeIni, build_gamecube_gamehacking_install_preview, dolphin_code_name,
    managed_names, stage_gamecube_gamehacking_install, stage_gamecube_gamehacking_removal,
};
pub use gamehacking_gamecube_provider::{
    GAMEHACKING_GAMECUBE_PROVIDER_ID, GameCubeCheatCodeDiagnostic, GameCubeCodeFormat,
    GameCubeGameHackingAdapter, GameCubeGameIdentity, GameCubeGamePageSummary,
    GameCubeIdentityState, GameCubeSysIdDiagnostics, GameHackingGameCubeCatalogue,
    GameHackingGameCubeCheat, GameHackingGameCubeFetchOptions, GameHackingGameCubeGame,
    GameHackingGameCubeIndexPage, GameHackingGameCubeIndexProgress, GameHackingGameCubeIndexRecord,
    GameHackingGameCubeIndexRefreshResult, GameHackingGameCubeMatch,
    GameHackingGameCubeMatchCandidate, GameHackingGameCubeMatchStatus,
    GameHackingGameCubeMatchStrength, GameHackingGameCubeProvider,
    apply_gamecube_page_format_labels, diagnose_gamecube_cheat_code_format,
    load_gamecube_catalogue, normalize_gamecube_game_id, parse_gamecube_sysid_diagnostics,
    parse_gamehacking_gamecube_export, parse_gamehacking_gamecube_index_page,
    summarize_gamecube_game_page,
};
pub use gamehacking_provider::{
    GAMEHACKING_PROVIDER_CHALLENGE_MESSAGE, GAMEHACKING_PROVIDER_ID, GameHackingCheat,
    GameHackingError, GameHackingErrorKind, GameHackingFetchOptions, GameHackingFetchOutcome,
    GameHackingGame, GameHackingIndexPage, GameHackingIndexProgress, GameHackingIndexRecord,
    GameHackingIndexRefreshResult, GameHackingMatch, GameHackingMatchCandidate,
    GameHackingMatchStatus, GameHackingMatchStrength, GameHackingProvider, GameHackingPs2Catalogue,
    GameHackingSystemAdapter, Ps2GameHackingAdapter, gamehacking_cache_root, load_ps2_catalogue,
    normalize_ps2_serial, parse_gamehacking_game_page, parse_gamehacking_pnach,
    parse_gamehacking_ps2_index_page,
};
pub use gamehacking_wii_provider::{
    GAMEHACKING_WII_PROVIDER_ID, GameHackingWiiCatalogue, GameHackingWiiCheat,
    GameHackingWiiFetchOptions, GameHackingWiiGame, GameHackingWiiIndexPage,
    GameHackingWiiIndexProgress, GameHackingWiiIndexRecord, GameHackingWiiIndexRefreshResult,
    GameHackingWiiMatch, GameHackingWiiMatchCandidate, GameHackingWiiMatchOutcome,
    GameHackingWiiMatchStatus, GameHackingWiiMatchStrength, GameHackingWiiProvider,
    WiiBrowserImportProvenance, WiiCatalogueCoverage, WiiCheatSafety, WiiCodeFormat,
    WiiGameIdentity, WiiIdentityState, WiiManualImportError, WiiManualImportErrorKind,
    WiiManualImportOutcome, build_wii_gamehacking_install_preview,
    import_wii_game_page_bootstrap_bytes, import_wii_game_page_bootstrap_file,
    import_wii_game_page_bytes, import_wii_game_page_file, import_wii_text_export_unverified,
    load_wii_catalogue, normalize_wii_game_id, parse_gamehacking_wii_index_page,
    parse_wii_game_page, stage_wii_gamehacking_install, stage_wii_gamehacking_removal,
};
pub use gecko_document::{
    DolphinCodeSectionKind, DolphinIniDocument, DolphinIniWarning, DolphinIniWarningKind,
    GeckoCode, GeckoCodeWarning, GeckoCodeWarningKind, GeckoMergeError, MAX_GECKO_CODE_LINES,
    MAX_GECKO_CODES, MAX_GECKO_LINE_BYTES, merge_external_action_replay_codes,
    merge_external_gecko_codes, parse_dolphin_ini, remove_named_codes,
    replace_gecko_enabled_section, replace_named_section,
};
pub use hatari_local::{
    HATARI_MAX_CONFIG_BYTES, HATARI_MAX_METADATA_BYTES, HATARI_MAX_PROFILES,
    HATARI_MAX_SAVE_STATE_CANDIDATES, HATARI_MAX_TOS_BYTES, HatariAudioSettings, HatariConfig,
    HatariDiscoveryError, HatariExecutable, HatariFloppy, HatariFloppyRepresentation,
    HatariGameInspection, HatariHealth, HatariIdentityAssociation, HatariIdentityState,
    HatariInputSettings, HatariInspectionWarning, HatariInstallationType, HatariMachineModel,
    HatariMachineSettings, HatariPathState, HatariProfile, HatariProfileDiscovery,
    HatariProfileDiscoveryRoots, HatariReadinessEvidence, HatariSaveStateInventory,
    HatariSelectedGame, HatariSelectedGameRequest, HatariStorage, HatariStorageMechanism,
    HatariTosHealth, HatariTosReference, HatariTosRom, HatariVideoSettings,
    assess_hatari_readiness, discover_hatari_profiles, inspect_hatari_game, parse_hatari_version,
};
pub use import_safety::{
    ActiveContentDisposition, ActiveContentPolicy, ImportConsentSummary, ImportInspectionState,
    ImportSourceKind, ImportTrustState, LocalSafetyScanningState, UNKNOWN_CODE_POLICY,
    automatic_execution_allowed, classify_active_content, trust_after_inspection,
};
pub use known_discoveries::{
    Access as KnownAccess, ActivationWay as KnownActivationWay, DiscoveryMatch,
    ExplorationLevel as KnownExploration, Fit as KnownFit, KNOWN_DISCOVERIES_MAX_BYTES,
    KnownDiscoveries, KnownDiscoveriesError, KnownDiscovery, KnownGame, KnownLaunch, KnownMystery,
    KnownProvenance, KnownRestoration, LaunchRefusal as KnownLaunchRefusal,
    LoadingLevel as KnownLoading, MAX_SESSION_STATE_BYTES, MatchGap as KnownGap, MuseumCounts,
    MuseumKind, NOT_TESTED_LABEL, PREVIOUS_LIST_NAME, Proof as KnownProof,
    RefreshReport as KnownRefreshReport, RestorationOrigin, RestorationRoom, RestorationVersion,
    Tier as KnownTier, TrySaves, discovery_serial, load_known_discoveries, parse_known_discoveries,
    refresh_known_discoveries, session_state_name, undo_refresh,
};
pub use launch_activation::{
    ActivationMethod, ActivationStep, LaunchMethod, MAME as EXPLORE_MAME, MAX_FRAME, runner_can,
};
pub use launch_memory::{LaunchMemory, cht_text as launch_memory_cht_text, memory_support};
pub use local_cheat_install::{
    LOCAL_CHEAT_SOURCE_NAME, LocalCheatFileDiscovery, LocalCheatFileError, LocalCheatFileLocation,
    discover_local_retroarch_cheat_file,
};
pub use local_cheat_install_dolphin::{
    LocalDolphinCodeKind, LocalDolphinDiscovery, LocalDolphinFileError, LocalDolphinInstallState,
    MAX_LOCAL_DOLPHIN_INI_BYTES, check_local_dolphin_install_state,
    discover_local_dolphin_cheat_file, stage_local_dolphin_codes,
};
pub use local_cheat_install_pcsx2::{
    LocalPcsx2Discovery, LocalPcsx2FileError, LocalPcsx2InstallState,
    check_local_pcsx2_install_state, discover_local_pcsx2_pnach_file,
};
pub use mame_cheat::{
    MAME_CHEAT_MAX_ACTIONS, MAME_CHEAT_MAX_DEPTH, MAME_CHEAT_MAX_ENTRIES,
    MAME_CHEAT_MAX_FILE_BYTES, MAME_CHEAT_MAX_PARAMETERS, MAME_CHEAT_MAX_SCRIPTS,
    MAME_CHEAT_MAX_TEXT_BYTES, MameCheatAction, MameCheatEntry, MameCheatFile, MameCheatInspection,
    MameCheatOutput, MameCheatParameter, MameCheatParameterItem, MameCheatParseError,
    MameCheatParseIssue, MameCheatPreview, MameCheatPreviewError, MameCheatPreviewRequest,
    MameCheatProvenance, MameCheatReadiness, MameCheatRuntimeState, MameCheatScript,
    MameNativeExpression, MameNormalizedWrite, MameScriptState, build_mame_cheat_preview,
    inspect_mame_cheat, load_mame_cheat, merge_mame_cheat, parse_mame_cheat_xml,
    render_mame_cheat_xml, set_mame_cheat_enabled,
};
pub use mednafen_cheat::{
    MEDNAFEN_CHEAT_MAX_BYTES, MEDNAFEN_CHEAT_MAX_ENTRIES, MEDNAFEN_CHEAT_MAX_LINE_BYTES,
    MEDNAFEN_CHEAT_MAX_LINES, MEDNAFEN_CHEAT_SOURCE_MODE, MednafenCheatEntry, MednafenCheatError,
    MednafenCheatFile, MednafenCheatOperation, MednafenCheatParseIssue, MednafenCheatPlan,
    MednafenCheatReadiness, MednafenCheatState, MednafenCheatTarget, MednafenEndian,
    MednafenLoadabilityFacts, MednafenMemorySpace, apply_mednafen_cheat_plan,
    build_mednafen_cheat_plan, mednafen_compatibility, mednafen_loadability_facts,
    mednafen_supported_systems, mednafen_system_for_platform, merge_mednafen_cheat_files,
    parse_mednafen_cheat_file, preview_mednafen_cheat_rollback, render_mednafen_cheat_file,
    rollback_mednafen_cheat,
};
pub use melonds_cheat::{
    MELONDS_CHEAT_MAX_BYTES, MELONDS_CHEAT_MAX_CODES, MELONDS_CHEAT_MAX_LINES,
    MELONDS_CHEAT_MAX_STRING_BYTES, MELONDS_CHEAT_MAX_WORDS_PER_CODE, MelonDsCheatApplyPlan,
    MelonDsCheatApplyRequest, MelonDsCheatCategory, MelonDsCheatCode, MelonDsCheatEntry,
    MelonDsCheatFile, MelonDsCheatFormat, MelonDsCheatItem, MelonDsCheatParseIssue,
    MelonDsCheatState, MelonDsLoadabilityFacts, MelonDsRomIdentity, MelonDsUsrCheatStatus,
    apply_melonds_cheat_plan, build_melonds_cheat_apply_plan, melonds_loadability_facts,
    parse_melonds_cheat_file, remove_melonds_cheat, render_melonds_cheat_file,
    set_melonds_cheat_state,
};
pub use melonds_local::{
    MELONDS_MAX_CONFIG_BYTES, MELONDS_MAX_PROFILES, MelonDsConfigInspection, MelonDsDiscoveryError,
    MelonDsExecutable, MelonDsFirmwareEvidence, MelonDsFirmwareMode, MelonDsFirmwareState,
    MelonDsGameRequest, MelonDsInstallationType, MelonDsLaunchBlocker, MelonDsLaunchBlockerKind,
    MelonDsNativeLaunchBinding, MelonDsProfile, MelonDsProfileDiscovery,
    MelonDsProfileDiscoveryRoots, discover_melonds_profiles, parse_melonds_version,
    resolve_melonds_native_launch_binding,
};
pub use mesen_local::{
    MESEN_MAX_CONFIG_BYTES, MESEN_MAX_PROFILES, MesenConfigInspection, MesenDiscoveryError,
    MesenExecutable, MesenInstallationType, MesenLaunchBlocker, MesenLaunchBlockerKind,
    MesenNativeLaunchBinding, MesenProfile, MesenProfileDiscovery, MesenProfileDiscoveryRoots,
    discover_mesen_profiles, parse_mesen_version, resolve_mesen_native_launch_binding,
};
pub use mgba_cheats::{
    MGBA_CHEAT_MAX_BYTES, MGBA_CHEAT_MAX_ENTRIES, MGBA_CHEAT_MAX_LINES_PER_ENTRY,
    MgbaCheatApplyPlan, MgbaCheatApplyReceipt, MgbaCheatCode, MgbaCheatEntry, MgbaCheatFile,
    MgbaCheatFormat, MgbaCheatIdentity, MgbaCheatIdentityEvidence, MgbaCheatIssue,
    MgbaCheatParseError, MgbaCheatReadiness, MgbaCheatState, MgbaCheatWriteError,
    MgbaCheatWriteResult, apply_mgba_cheat_plan, build_mgba_cheat_apply_plan,
    merge_mgba_cheat_entry, parse_mgba_cheat_file, remove_mgba_cheat_entry, render_mgba_cheat_file,
    set_mgba_cheat_state,
};
pub use mgba_local::{
    MGBA_MAX_CONFIG_BYTES, MGBA_MAX_EXECUTABLE_BYTES, MGBA_MAX_PROFILES, MgbaBiosState,
    MgbaConfigInspection, MgbaDiscoveryError, MgbaExecutable, MgbaGameRequest,
    MgbaInstallationType, MgbaLaunchBlocker, MgbaLaunchBlockerKind, MgbaNativeLaunchBinding,
    MgbaProfile, MgbaProfileDiscovery, MgbaProfileDiscoveryRoots, discover_mgba_profiles,
    parse_mgba_version, resolve_mgba_native_launch_binding,
};
pub use n64_gameshark::{
    N64CheatCode, N64CheatDecodeResult, N64CheatIssue, N64CheatOpcode, N64CheatProjection,
    N64CheatReadiness, N64CheatRegion, N64CheatRevisionEvidence, N64MasterCodeState,
    N64NormalizedOperation, N64ProjectionTarget, N64RomByteOrder, N64RomIdentity,
    decode_n64_gameshark, inspect_n64_rom_header, project_n64_cheat,
};
pub use openmsx_local::FLATPAK_APP_ID as OPENMSX_FLATPAK_APP_ID;
pub use openmsx_local::{
    OpenMsxExecutable, OpenMsxInstallationType, OpenMsxProfile, OpenMsxProfileDiscovery,
    OpenMsxProfileDiscoveryRoots, OpenMsxReadinessEvidence, assess_openmsx_readiness,
    discover_openmsx_profiles, flatpak_launchers, is_flatpak_launcher,
};
pub use pcengine_cd_firmware::{
    KNOWN_SYSTEM_CARDS, KnownSystemCard, MAX_SYSTEM_CARD_BYTES, MAX_SYSTEM_CARD_CANDIDATES,
    PceCdEmulatorFirmwarePolicy, PceCdFirmwareOutcome, PceCdFirmwareReadiness,
    PceCdTitleRequirement, SystemCardClass, SystemCardRegion, VerifiedSystemCard,
    any_unverified_candidate_present, best_verified_card_class, classify_system_card_file,
    inventory_system_cards, match_known_system_card, resolve_pcengine_cd_firmware,
};
pub use pcsx2::{
    HostReadOnlyFilesystem, Pcsx2CandidateKind, Pcsx2DiscoveryConfidence, Pcsx2DiscoveryRoots,
    Pcsx2InstallationCandidate, ReadOnlyFilesystem, ReadOnlyPcsx2Adapter,
};
pub use pcsx2_firmware::{
    FlatpakAccess, PCSX2_CHOOSES_WORDS, Pcsx2BiosAnswer, Pcsx2BiosFinding, Pcsx2BiosSelection,
    Pcsx2BiosVerificationOutcome, Pcsx2GameInspectionWithFirmware, Pcsx2VerifiedBios,
    bounded::BoundedGate as BoundedPathGate, flatpak_app_id_of, flatpak_existing_access,
    flatpak_own_folder, inspect_pcsx2_game_with_firmware_evidence, lexical_normal,
    pcsx2_bios_read_grants, pcsx2_bios_read_only_note, pcsx2_profile_bios_answer,
    pcsx2_profile_bios_inputs, pcsx2_profile_bios_selection, pcsx2_profile_bios_verification,
    resolve_pcsx2_bios, select_pcsx2_bios,
};
pub use pcsx2_identity::{
    Pcsx2GameIdentity, Pcsx2IdentityState, Pcsx2ProfileChoiceError, confirmed_pcsx2_profile,
    pcsx2_cheats_directory,
};
pub use pcsx2_install_plan::{
    Pcsx2InstallPlanError, Pcsx2InstallPlanErrorKind, Pcsx2InstallPreview,
    Pcsx2InstallPreviewRequest, StagedPcsx2LegacyMigration, StagedPcsx2Pnach,
    build_pcsx2_install_preview, build_pcsx2_legacy_migration_preview, load_existing_pcsx2_pnach,
    pcsx2_crc_filename, pcsx2_pnach_filename, stage_pcsx2_pnach,
};
pub use pcsx2_local::{
    PCSX2_MAX_CONFIG_BYTES, PCSX2_MAX_DIRECTORIES_TRAVERSED, PCSX2_MAX_DIRECTORY_DEPTH,
    PCSX2_MAX_ENTRIES_VISITED, PCSX2_MAX_LINE_BYTES, PCSX2_MAX_LINES_PER_FILE,
    PCSX2_MAX_MEMCARD_CANDIDATES, PCSX2_MAX_PATCH_DIRECTORIES_PER_PROFILE,
    PCSX2_MAX_PNACH_FILE_BYTES, PCSX2_MAX_PNACH_FILES, PCSX2_MAX_PROFILES,
    PCSX2_MAX_SAVESTATE_CANDIDATES, PCSX2_MAX_TEXTURE_FILES, PCSX2_MAX_TOTAL_PNACH_BYTES,
    Pcsx2BiosInfo, Pcsx2BiosVerification, Pcsx2CheatInspection, Pcsx2Config, Pcsx2ControllerInfo,
    Pcsx2DirectoryIdentity, Pcsx2DiscoveryError, Pcsx2Executable, Pcsx2GameInspection,
    Pcsx2GameRequest, Pcsx2Health, Pcsx2InspectionError, Pcsx2InspectionWarning,
    Pcsx2InspectionWarningKind, Pcsx2InstallationType, Pcsx2LaunchBlocker, Pcsx2LaunchBlockerKind,
    Pcsx2MatchResult, Pcsx2MatchState, Pcsx2MemcardInfo, Pcsx2MemcardKind, Pcsx2MemcardSlot,
    Pcsx2MemcardSlotSource, Pcsx2MemcardSlotState, Pcsx2MemcardSlots, Pcsx2NativeLaunchBinding,
    Pcsx2PatchCategory, Pcsx2PatchDirectory, Pcsx2PatchDirectoryState, Pcsx2PnachFile,
    Pcsx2PnachInventory, Pcsx2Profile, Pcsx2ProfileBlocker, Pcsx2ProfileBlockerKind,
    Pcsx2ProfileDiscovery, Pcsx2ProfileDiscoveryRoots, Pcsx2ProfileScope, Pcsx2SaveStateInventory,
    Pcsx2SerialMapping, Pcsx2Settings, Pcsx2TextureInventory, Pcsx2UserDirectoryMode,
    discover_pcsx2_profiles, inspect_pcsx2_game, inspect_pcsx2_profile,
    inspect_pcsx2_profile_with_activation, match_pcsx2_inventory, parse_pcsx2_version,
    pcsx2_bios_folder, pcsx2_configured_folder, pcsx2_old_portable_id_names, pcsx2_profile_folder,
    resolve_pcsx2_memcard_slots, resolve_pcsx2_native_launch_binding,
};
pub use pcsx2_pnach::{
    MAX_MANAGED_PNACH_BLOCKS, MAX_MANAGED_PNACH_BYTES, ManagedPnachCheat, PnachDocument,
    PnachDocumentError, PnachDocumentErrorKind, PnachPatchLine, RawManagedBlock,
    append_raw_managed_blocks, extract_managed_blocks, merge_managed_pnach_cheats,
    parse_pnach_document, remove_managed_blocks,
};
pub use pcsx2_provider::{
    Pcsx2CandidateBlockedReason, Pcsx2CheatCandidate, Pcsx2CheatCategory, Pcsx2CheatCompatibility,
    Pcsx2CheatConfidence, Pcsx2CheatProviderCatalogue, Pcsx2CheatProviderRecord,
    Pcsx2CheatSelection, Pcsx2ProviderTrust, build_pcsx2_cheat_candidates,
    selected_pcsx2_managed_cheats,
};
pub use pcsx2_temp_cheat_readiness::{
    PCSX2_USER_DATA_FOLDER_KEYS, Pcsx2FolderEntry, Pcsx2FolderRouting, Pcsx2RuntimeProofItem,
    Pcsx2StagingRequirement, Pcsx2TempCheatBlocker, Pcsx2TempCheatBlockerKind, Pcsx2TempCheatInput,
    Pcsx2TempCheatReadiness, Pcsx2TempCheatVerdict, plan_pcsx2_temporary_cheat_launch,
};
pub use pcsx2_texture_pack::{
    PCSX2_TEXTURE_PACK_FORMAT, PCSX2_TEXTURE_PACK_MAX_FILES, PCSX2_TEXTURE_PACK_MAX_TOTAL_BYTES,
    PCSX2_TEXTURE_PACK_SOURCE_MODE, Pcsx2TextureIdentity, Pcsx2TexturePackApplyResult,
    Pcsx2TexturePackError, Pcsx2TexturePackErrorKind, Pcsx2TexturePackFile,
    Pcsx2TexturePackInspection, Pcsx2TexturePackPlan, Pcsx2TexturePackPreviewRequest,
    Pcsx2TexturePackRejectedFile, build_pcsx2_texture_pack_preview,
    build_pcsx2_texture_pack_transaction_plan, execute_pcsx2_texture_pack_apply,
    inspect_pcsx2_texture_pack, pcsx2_texture_destination_root, verified_pcsx2_texture_identity,
};
pub use ppsspp_cwcheat::{
    PPSSPP_CWCHEAT_MAX_BYTES, PPSSPP_CWCHEAT_MAX_CODE_LINES, PPSSPP_CWCHEAT_MAX_ENTRIES,
    PPSSPP_CWCHEAT_MAX_LINE_BYTES, PPSSPP_CWCHEAT_MAX_LINES, PpssppCheatEntry, PpssppCheatFile,
    PpssppCheatGame, PpssppCheatLine, PpssppCheatParseIssue, PpssppCheatState,
    PpssppCwCheatPreview, PpssppCwCheatStaged, PpssppGlobalCheatState, PpssppReloadRequirement,
    build_ppsspp_cwcheat_preview, merge_ppsspp_cheat, normalize_game_id, parse_ppsspp_cwcheat,
    parse_ppsspp_cwcheat_file, ppsspp_global_cheat_state, remove_ppsspp_cheat,
    render_ppsspp_cwcheat, set_ppsspp_cheat_state,
};
pub use ppsspp_local::{
    PPSSPP_MAX_CHEAT_BYTES, PPSSPP_MAX_CHEAT_ENTRIES, PPSSPP_MAX_CONFIG_BYTES,
    PPSSPP_MAX_ENTRIES_VISITED, PPSSPP_MAX_PROFILES, PPSSPP_MAX_TEXTURE_DEPTH,
    PPSSPP_MAX_TEXTURE_FILES, PpssppCheatInventory, PpssppDiscoveryError, PpssppExecutable,
    PpssppGameIdMapping, PpssppGameInspection, PpssppGameRequest, PpssppGlobalConfig, PpssppHealth,
    PpssppInspectionWarning, PpssppInspectionWarningKind, PpssppInstallationType,
    PpssppLaunchBlocker, PpssppLaunchBlockerKind, PpssppNativeLaunchBinding, PpssppProfile,
    PpssppProfileBlocker, PpssppProfileBlockerKind, PpssppProfileDiscovery,
    PpssppProfileDiscoveryRoots, PpssppProfileScope, PpssppSaveDataInventory, PpssppSettings,
    PpssppTextureInventory, discover_ppsspp_profiles, inspect_ppsspp_game, parse_ppsspp_version,
    resolve_ppsspp_native_launch_binding,
};
pub use ppsspp_texture_pack::{
    PPSSPP_TEXTURE_PACK_MANIFEST_FORMAT, PPSSPP_TEXTURE_PACK_MAX_FILES,
    PPSSPP_TEXTURE_PACK_MAX_TOTAL_BYTES, PPSSPP_TEXTURE_PACK_SOURCE_MODE, PpssppTextureIdentity,
    PpssppTexturePackApplyResult, PpssppTexturePackBuildPreview, PpssppTexturePackBuildRequest,
    PpssppTexturePackError, PpssppTexturePackErrorKind, PpssppTexturePackFile,
    PpssppTexturePackManifest, PpssppTexturePackPlan, PpssppTexturePackPreviewRequest,
    PpssppTexturePackRejectedFile, build_ppsspp_texture_pack_manifest,
    build_ppsspp_texture_pack_preview, build_ppsspp_texture_pack_transaction_plan,
    execute_ppsspp_texture_pack_apply, ppsspp_texture_destination_root,
    validate_ppsspp_texture_pack_manifest, verified_ppsspp_texture_identity,
};
pub use ps2_codebreaker::{
    MAX_CODEBREAKER_INPUT_BYTES, MAX_CODEBREAKER_LINES, PS2_CODEBREAKER_CIPHER_CRATE,
    PS2_CODEBREAKER_HOOK_EXCLUSION_RATIONALE, PS2_CODEBREAKER_PREVIEW_VERSION,
    Ps2CodebreakerDeclaredGame, Ps2CodebreakerError, Ps2CodebreakerExcludedHook,
    Ps2CodebreakerFamily, Ps2CodebreakerKeyMode, Ps2CodebreakerOutcome, Ps2CodebreakerPreview,
    Ps2CodebreakerProvenance, Ps2CodebreakerRecord, Ps2CodebreakerRefusal, Ps2CodebreakerRole,
    Ps2CodebreakerVersion, preview_ps2_codebreaker,
};
pub use resolved_emulator_profile::{
    EmulatorDestinationDirectories, EmulatorInstallationType, EmulatorProfileConfidence,
    ResolvedEmulatorProfile,
};
pub use retrieval::{HttpsMetadataFetcher, MetadataFetcher};
pub use retroarch::{
    CoreAssociation, CoreMatchDisposition, CoreSelectionSource, DestinationKind, PlaylistEvidence,
    PlaylistMatchConfidence, ProposedDestination, RetroArchAdvisoryEntry, RetroArchAdvisoryPlan,
    RetroArchAdvisorySummary, RetroArchProfileOutcome,
    preview_retroarch_patch_and_cheat_destinations,
};
pub use retroarch_bezel::{
    BezelAutomaticRollback, RetroArchBezelApplyError, RetroArchBezelApplyOptions,
    RetroArchBezelApplyReport, apply_retroarch_bezel_plan, apply_retroarch_bezel_plan_reported,
    flatpak_overlay_root, prepare_retroarch_bezel_plan,
};
pub use retroarch_cheat_guard::{
    CHEAT_FILE_WRITES, MAX_FINGERPRINT_BYTES, OWN_CHEATS_KEPT, WrittenCht,
    execute_guarded_cheat_apply, execute_guarded_cheat_rollback, game_fingerprint, record_tie,
    retroarch_cheat_replaceable, retroarch_preview_replaceable, tie_to_current_contents,
    written_cht_for_game,
};
pub use retroarch_cheat_library::{
    RETROARCH_CHEAT_LIBRARY_MAX_DEPTH, RETROARCH_CHEAT_LIBRARY_MAX_ENTRIES,
    RETROARCH_LOCAL_MAX_DIRECTORIES, RETROARCH_LOCAL_MAX_FILE_BYTES, RETROARCH_LOCAL_MAX_FILES,
    RETROARCH_LOCAL_MAX_TOTAL_BYTES, RetroArchCheatLibraryInspection, RetroArchCheatLibraryState,
    RetroArchLocalCheatMatchState, inspect_retroarch_cheat_library,
    inspect_retroarch_cheat_library_for_game,
};
pub use retroarch_cheat_setup::{
    RETROARCH_CHEAT_SETUP_SCHEMA_VERSION, RetroArchCheatSetupDiscovery, RetroArchCheatSetupError,
    RetroArchCheatSetupMessage, RetroArchCheatSetupNextStep, RetroArchCheatSetupPlan,
    RetroArchCheatSetupPlannedAction, RetroArchCheatSetupPlannedEntry, RetroArchCheatSetupPreview,
    RetroArchCheatSetupPreviewSummary, RetroArchCheatSetupProfile,
    RetroArchCheatSetupProfileBlocker, RetroArchCheatSetupProfileState, RetroArchCheatSetupResult,
    RetroArchCheatSetupStatus, build_retroarch_cheat_setup_plan,
    discover_retroarch_cheat_setup_profiles,
    discover_retroarch_cheat_setup_profiles_with_core_directory_override,
    resolve_retroarch_cheat_setup_profile,
};
pub use retroarch_inventory::{
    ArtifactAssociation, ArtifactAssociationConfidence, ArtifactCatalogueGame,
    ArtifactConflictState, ArtifactDiagnostic, ArtifactDiagnosticSeverity, ArtifactKind,
    ArtifactPlaylistEvidence, CheatFileSummary, RetroArchArtifactDestination,
    RetroArchArtifactFinding, RetroArchArtifactInventory, RetroArchArtifactSummary,
};
pub use retroarch_materialization::{
    RETROARCH_MAX_MATERIALIZED_ENTRIES, RetroArchMaterializationError,
    RetroArchMaterializationErrorKind, RetroArchMaterializationRequest,
    RetroArchMaterializedPreview, RetroArchMaterializedSource,
    materialize_retroarch_shared_preview,
};
pub use rmg_local::{
    RMG_MAX_EXPLICIT_EXECUTABLES, RmgExecutable, RmgInstallationType, RmgLaunchBlocker,
    RmgLaunchBlockerKind, RmgNativeLaunchBinding, RmgProfile, RmgProfileDiscovery,
    RmgProfileDiscoveryRoots, discover_rmg_profiles, parse_rmg_version,
    resolve_rmg_native_launch_binding,
};
pub use rpcs3_local::{
    RPCS3_MAX_DLC_ENTRIES, RPCS3_MAX_ENTRIES_VISITED, RPCS3_MAX_PATCH_ENTRIES, RPCS3_MAX_PROFILES,
    RPCS3_MAX_SAVE_TROPHY_CANDIDATES, RPCS3_MAX_SFO_SCAN_ENTRIES, Rpcs3DiscoveryError,
    Rpcs3DlcEntry, Rpcs3DlcInventory, Rpcs3Executable, Rpcs3FirmwareStatus, Rpcs3GameIdMapping,
    Rpcs3GameInspection, Rpcs3GameRequest, Rpcs3Health, Rpcs3InspectionWarning,
    Rpcs3InspectionWarningKind, Rpcs3InstallationType, Rpcs3InstalledGame, Rpcs3LaunchBinding,
    Rpcs3LaunchBlocker, Rpcs3LaunchBlockerKind, Rpcs3PatchEntry, Rpcs3PatchInventory,
    Rpcs3PerGameConfig, Rpcs3Profile, Rpcs3ProfileBlocker, Rpcs3ProfileBlockerKind,
    Rpcs3ProfileDiscovery, Rpcs3ProfileDiscoveryRoots, Rpcs3ProfileScope, Rpcs3SaveTrophyInventory,
    Rpcs3Settings, Rpcs3UpdateInfo, discover_rpcs3_profiles, inspect_rpcs3_game,
    parse_rpcs3_version, resolve_rpcs3_each_copy, resolve_rpcs3_native_launch_binding,
};
pub use rpcs3_ordinary_mod::{
    RPCS3_ORDINARY_MOD_MAX_FILES, RPCS3_ORDINARY_MOD_MAX_SFO_BYTES,
    RPCS3_ORDINARY_MOD_MAX_TOTAL_BYTES, RPCS3_ORDINARY_MOD_SOURCE_MODE,
    Rpcs3OrdinaryModApplyResult, Rpcs3OrdinaryModArchiveInspection, Rpcs3OrdinaryModError,
    Rpcs3OrdinaryModErrorKind, Rpcs3OrdinaryModInspection, Rpcs3OrdinaryModPlan,
    apply_rpcs3_ordinary_mod, build_rpcs3_ordinary_mod_plan,
    build_rpcs3_ordinary_mod_transaction_plan, inspect_rpcs3_ordinary_mod,
    inspect_rpcs3_ordinary_mod_zip, preview_rpcs3_ordinary_mod_rollback,
    rollback_rpcs3_ordinary_mod, rpcs3_ordinary_mod_destination_root,
};
pub use rpcs3_patch::{
    RPCS3_PATCH_ENGINE_VERSION, RPCS3_PATCH_MAX_BYTES, RPCS3_PATCH_MAX_ENTRIES,
    RPCS3_PATCH_MAX_LINES, RPCS3_PATCH_MAX_OPS, RPCS3_PATCH_SOURCE_MODE, Rpcs3PatchEntryDefinition,
    Rpcs3PatchError, Rpcs3PatchFile, Rpcs3PatchGroup, Rpcs3PatchIssue, Rpcs3PatchLoadabilityFacts,
    Rpcs3PatchOperation, Rpcs3PatchPlan, Rpcs3PatchReadiness, Rpcs3PatchSelection, Rpcs3PatchState,
    apply_rpcs3_patch, build_rpcs3_patch_plan, inspect_rpcs3_patch_subset, merge_rpcs3_patch_files,
    parse_rpcs3_patch_yaml, preview_rpcs3_patch_rollback, readiness as rpcs3_patch_readiness,
    render_rpcs3_patch_activation_config, render_rpcs3_patch_yaml, rollback_rpcs3_patch,
    rpcs3_patch_loadability_facts,
};
pub use sameboy_local::{
    SAMEBOY_MAX_CONFIG_BYTES, SAMEBOY_MAX_PROFILES, SameBoyBootRomEvidence, SameBoyBootRomState,
    SameBoyConfigInspection, SameBoyDiscoveryError, SameBoyExecutable, SameBoyInstallationType,
    SameBoyLaunchBlocker, SameBoyLaunchBlockerKind, SameBoyNativeLaunchBinding, SameBoyProfile,
    SameBoyProfileDiscovery, SameBoyProfileDiscoveryRoots, discover_sameboy_profiles,
    parse_sameboy_version, resolve_sameboy_native_launch_binding,
};
pub use saturn_action_replay::{
    SATURN_ACTION_REPLAY_MAX_BYTES, SATURN_ACTION_REPLAY_MAX_CODES, SaturnCheatCode,
    SaturnCheatDecodeResult, SaturnCheatIdentityEvidence, SaturnCheatIssue, SaturnCheatOpcode,
    SaturnCheatReadiness, decode_saturn_action_replay, saturn_cheat_document,
};
pub use scummvm_trainer::{
    ScummVmTrainerApplyOptions, ScummVmTrainerConflict, ScummVmTrainerConflictKind,
    ScummVmTrainerError, ScummVmTrainerIdentity, ScummVmTrainerOption, ScummVmTrainerOptionKind,
    ScummVmTrainerPreview, ScummVmTrainerReadiness, ScummVmTrainerRequest, ScummVmTrainerSelection,
    ScummVmTrainerValue, apply_scummvm_trainer_preview, build_scummvm_trainer_preview,
    scummvm_trainer_options,
};
pub use shared_preview::{
    PREVIEW_MAX_BYTES_PER_FILE, PREVIEW_MAX_CONFLICTS, PREVIEW_MAX_DESTINATION_FILES_HASHED,
    PREVIEW_MAX_DESTINATION_PATHS, PREVIEW_MAX_ENTRIES, PREVIEW_MAX_SOURCE_FILES_HASHED,
    PREVIEW_MAX_TOTAL_BYTES_HASHED, PREVIEW_MAX_WARNINGS, PreviewAdapter, PreviewBlocker,
    PreviewBlockerKind, PreviewConflict, PreviewConflictKind, PreviewDestinationState,
    PreviewEligibility, PreviewIdentity, PreviewIdentityKind, PreviewIdentityState,
    PreviewMatchStrength, PreviewProposedAction, PreviewSourceItem, PreviewState, PreviewSummary,
    PreviewWarning, PreviewWarningKind, SharedPreviewEntry, SharedPreviewError,
    SharedPreviewReport, SharedPreviewRequest, build_shared_preview,
};
#[cfg(feature = "test-support")]
pub use shared_transaction::set_test_replaced_checkpoint_fault;
#[cfg(feature = "test-support")]
pub use shared_transaction::set_test_rollback_restore_fault;
#[cfg(feature = "test-support")]
pub use shared_transaction::set_test_terminal_journal_fault;
pub use shared_transaction::{
    SHARED_APPLY_SCHEMA_VERSION, SHARED_DURABLE_JOURNAL_SCHEMA_VERSION, SHARED_MAX_BACKUP_BYTES,
    SHARED_MAX_CREATED_DIRECTORIES, SHARED_MAX_ENTRIES, SHARED_MAX_FAILURES,
    SHARED_MAX_HISTORY_JOURNALS, SHARED_MAX_JOURNAL_BYTES, SHARED_MAX_MATERIALIZED_BYTES,
    SHARED_MAX_ROLLBACK_ENTRIES, SHARED_MAX_SOURCE_BYTES, SHARED_MAX_TEMP_FILES,
    SHARED_MAX_TOTAL_WRITTEN_BYTES, SHARED_MAX_WARNINGS, SharedAdapterWriteSupport,
    SharedApplyConfirmation, SharedApplyContext, SharedApplyEntry, SharedApplyFailure,
    SharedApplyFailureKind, SharedApplyJournal, SharedApplyOptions, SharedApplyOutcome,
    SharedApplyResult, SharedApplyStatus, SharedContentVerification, SharedDestinationOutcome,
    SharedDurableEntry, SharedDurableJournal, SharedEntryDestination, SharedEntryRecoveryState,
    SharedHistoryReport, SharedInterruptedApplyOutcome, SharedInterruptedApplyRecovery,
    SharedJournalWarning, SharedMaterializedOutput, SharedPendingOperation,
    SharedPendingRecoveryPlan, SharedPlanEntry, SharedPublicationState, SharedRecoveryState,
    SharedRollbackConfirmation, SharedRollbackEntry, SharedRollbackOptions, SharedRollbackOutcome,
    SharedRollbackPermissions, SharedRollbackPreview, SharedRollbackResult, SharedTransactionPath,
    SharedTransactionPlan, SharedTransactionStage, adapter_write_support,
    build_shared_transaction_plan, default_shared_backup_root, default_shared_history_root,
    discover_pending_operations, discover_shared_apply_history, execute_shared_apply,
    execute_shared_materialized_apply, execute_shared_rollback, generate_shared_operation_id,
    plan_pending_recovery, preview_shared_rollback, recover_interrupted_shared_applies,
    require_dolphin_managed_gamehacking_verification, require_local_mod_package_verification,
    require_retroarch_bezel_verification, seal_shared_transaction_plan, shared_destination_outcome,
    shared_entry_destination, shared_rollback_can_reverse,
};
pub use snes9x_local::{
    SNES9X_MAX_PROFILES, SNES9X_NATIVE_BINARY_NAMES, Snes9xExecutable, Snes9xInstallationType,
    Snes9xLaunchBlocker, Snes9xLaunchBlockerKind, Snes9xNativeLaunchBinding, Snes9xProfile,
    Snes9xProfileDiscovery, Snes9xProfileDiscoveryRoots, discover_snes9x_profiles,
    parse_snes9x_version, resolve_snes9x_native_launch_binding,
};
pub use staging_job::{new_staging_job_root, retire_completed_staging_job};
pub use stella_local::{
    STELLA_MAX_EXPLICIT_EXECUTABLES, StellaExecutable, StellaInstallationType, StellaLaunchBlocker,
    StellaLaunchBlockerKind, StellaNativeLaunchBinding, StellaProfile, StellaProfileDiscovery,
    StellaProfileDiscoveryRoots, discover_stella_profiles, parse_stella_version,
    resolve_stella_native_launch_binding,
};
pub use three_ds_cheat::{
    THREE_DS_CHEAT_MAX_BYTES, THREE_DS_CHEAT_MAX_ENTRIES, THREE_DS_CHEAT_MAX_LINES,
    ThreeDsCheatCode, ThreeDsCheatEntry, ThreeDsCheatFile, ThreeDsCheatIssue,
    ThreeDsCheatReadiness, ThreeDsCheatState, ThreeDsCheatVersion, assess_three_ds_version,
    merge_three_ds_cheat_file, parse_three_ds_cheat_file, render_three_ds_cheat_file,
    three_ds_cheat_document,
};
pub use tsugaru_local::{
    TSUGARU_EXECUTABLE_NAME, TSUGARU_FIRMWARE_DIRECTORY_ENV, TSUGARU_ROM_DIRECTORY_ENV,
    TsugaruExecutable, TsugaruFirmwareState, TsugaruInstallationType, TsugaruProfile,
    TsugaruProfileDiscovery, TsugaruProfileDiscoveryRoots, discover_tsugaru_profiles,
    resolve_tsugaru_native_launch_binding,
};
pub use unreachable_install::{
    SetAsideInstall, UnreachableInstall, UnreachableInstallFile, put_back_set_aside_install,
    review_set_aside_installs, review_unreachable_install, set_aside_installs,
    set_aside_unreachable_install, unreachable_installs,
};
pub use user_cheat_import::{
    USER_CHEAT_MAX_CHEATS_PER_FILE, USER_CHEAT_MAX_DEPTH, USER_CHEAT_MAX_FILE_BYTES,
    USER_CHEAT_MAX_FILES_VISITED, USER_CHEAT_MAX_PATH_BYTES, USER_CHEAT_MAX_TOTAL_BYTES,
    USER_CHEAT_MAX_WARNINGS, UserCheatCandidate, UserCheatDiagnostic, UserCheatDiagnosticKind,
    UserCheatDuplicate, UserCheatEvidence, UserCheatFormat, UserCheatImportError,
    UserCheatImportLimits, UserCheatImportReport, UserCheatLibraryGame, UserCheatMatch,
    UserCheatMatchState, UserCheatProvenance, UserCheatSourceOrigin, scan_user_cheat_directory,
    scan_user_cheat_directory_with_limits, scan_user_cheat_file, scan_user_cheat_file_with_limits,
};
pub use user_exhibit::{
    BEHAVIOUR_VERIFIED, CheatExport, ExhibitRefusal, MemoryWrite, VerificationRun,
    exhibit_from_export,
};
pub use vice_c64_cheat::{
    ViceCheatCommand, ViceCheatIdentity, ViceCheatIssue, ViceCheatProjection, ViceCheatReadiness,
    ViceMemoryTarget, classify_c64_memory, project_vice_c64_pokes, vice_cheat_identity_strength,
};
pub use vice_local::{
    VICE_MAX_EXPLICIT_EXECUTABLES, ViceC64ExecutableKind, ViceExecutable, ViceInstallationType,
    ViceLaunchBlocker, ViceLaunchBlockerKind, ViceNativeLaunchBinding, ViceProfile,
    ViceProfileDiscovery, ViceProfileDiscoveryRoots, ViceReadinessEvidence, assess_vice_readiness,
    discover_vice_profiles, one_per_install as one_vice_per_install, other_machine_of_same_vice,
    parse_vice_version, resolve_vice_native_launch_binding,
    start_script_target as vice_start_script_target,
};
pub use vita3k_local::{
    VITA3K_MAX_CONFIG_BYTES, VITA3K_MAX_PROFILES, VITA3K_MAX_SFO_BYTES, Vita3kConfigInspection,
    Vita3kContentDisposition, Vita3kDiscoveryError, Vita3kExecutable, Vita3kFirmwareState,
    Vita3kInstallationType, Vita3kInstalledTitle, Vita3kLaunchBlocker, Vita3kLaunchBlockerKind,
    Vita3kLicenseState, Vita3kNativeLaunchBinding, Vita3kProfile, Vita3kProfileBlocker,
    Vita3kProfileBlockerKind, Vita3kProfileDiscovery, Vita3kProfileDiscoveryRoots,
    Vita3kProfileReadiness, Vita3kReadinessEvidence, assess_vita3k_profile,
    assess_vita3k_readiness, classify_vita3k_content, discover_vita3k_profiles,
    inspect_installed_title, parse_vita3k_version, resolve_vita3k_native_launch_binding,
};
pub use whdload_trainer::{
    TrainerOption, TrainerOptionChoice, TrainerOptionConflict, TrainerOptionConflictKind,
    TrainerOptionKind, TrainerOptionReadiness, TrainerOptionSelection, TrainerOptionSource,
    TrainerOptionValue, WHDLOAD_TRAINER_MAX_CONFIG_BYTES, WhdloadTrainerApplyOptions,
    WhdloadTrainerError, WhdloadTrainerIdentity, WhdloadTrainerLaunchProjection,
    WhdloadTrainerPreview, WhdloadTrainerReadiness, WhdloadTrainerRequest,
    apply_whdload_trainer_preview, build_whdload_trainer_preview,
    project_whdload_trainer_launch_options, project_whdload_trainer_options,
    render_whdload_arguments,
};
pub use whdload_trainer_discovery::{
    WhdloadTrainerDiscovery, WhdloadTrainerDiscoveryState, discover_whdload_trainer_options,
};
pub use whdload_trainer_storage::{
    WHDLOAD_TRAINER_OPTION_EXTENSION, WHDLOAD_TRAINER_OPTION_FOLDER, WhdloadTrainerStorageError,
    whdload_trainer_option_file, whdload_trainer_option_file_in,
};
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use xemu_local::set_flatpak_launcher_for_test as set_xemu_flatpak_launcher_for_test;
pub use xemu_local::{
    FLATPAK_APP_ID as XEMU_FLATPAK_APP_ID, XEMU_MAX_CONFIG_BYTES, XEMU_MAX_PROFILES, XemuConfig,
    XemuDiscoveryError, XemuExecutable, XemuGameIdMapping, XemuGameInspection, XemuGameRequest,
    XemuHealth, XemuInstallationType, XemuLaunchBlocker, XemuLaunchBlockerKind,
    XemuNativeLaunchBinding, XemuOnce, XemuProfile, XemuProfileBlocker, XemuProfileBlockerKind,
    XemuProfileDiscovery, XemuProfileDiscoveryRoots, XemuProfileScope, XemuSystemFile,
    XemuSystemFileKind, XemuSystemFileState, XemuWarning, XemuWarningKind, discover_xemu_profiles,
    inspect_xemu_game, parse_xemu_version, resolve_xemu_native_launch_binding, xemu_programs_found,
};
pub use xenia_install_plan::{
    LoadedXeniaDestination, MAX_EXISTING_XENIA_PATCH_BYTES, MAX_STAGED_XENIA_PATCH_BYTES,
    StagedXeniaPatchFile, XeniaCandidate, XeniaCandidateCompatibility, XeniaCandidateEvidence,
    XeniaCandidateOutcome, XeniaInstallPlanError, XeniaInstallPlanErrorKind, XeniaInstallPreview,
    XeniaInstallPreviewRequest, XeniaOutcomeBlockedReason, XeniaPatchSelection,
    XeniaPatchSelectionEntry, build_xenia_candidates, build_xenia_install_preview,
    load_xenia_destination, stage_xenia_patch_file,
};
pub use xenia_local::{
    LocalXeniaDiscovery, LocalXeniaFileError, LocalXeniaInstallState, MAX_LOCAL_XENIA_PATCH_BYTES,
    XENIA_MAX_PROFILES, XENIA_STANDARD_PROFILE_FOLDER, XeniaDirectoryIdentity,
    XeniaInstallationType, XeniaLaunchBinding, XeniaLaunchBlocker, XeniaLaunchBlockerKind,
    XeniaPatchesDirectoryState, XeniaProfile, XeniaProfileBlocker, XeniaProfileBlockerKind,
    XeniaProfileDiscovery, XeniaProfileDiscoveryRoots, XeniaProfileScope,
    check_local_xenia_install_state, discover_local_xenia_patch_file, discover_xenia_profiles,
    load_local_xenia_destination, resolve_xenia_launch_binding, resolve_xenia_launch_binding_with,
    stage_local_xenia_patch_file, standard_xenia_configuration_root,
    validate_chosen_xenia_executable, xenia_data_home_from_environment, xenia_profile_data_home,
};
pub use xenia_patch_document::{
    MAX_BYTE_ARRAY_BYTES, MAX_HASHES_PER_FILE, MAX_MEDIA_IDS_PER_FILE, MAX_PATCH_FILE_BYTES,
    MAX_PATCHES_PER_FILE, MAX_STRING_VALUE_BYTES, MAX_WRITES_PER_PATCH, XeniaDocumentWarning,
    XeniaDocumentWarningKind, XeniaPatch, XeniaPatchDocument, XeniaPatchWarning,
    XeniaPatchWarningKind, XeniaPatchWrite, XeniaWriteKind, XeniaWriteValue,
    parse_xenia_patch_toml,
};
pub use xenia_provider::{
    XENIA_PROVIDER_FILE_MAX_BYTES, XENIA_PROVIDER_ID, XENIA_PROVIDER_INDEX_FRESH_SECONDS,
    XENIA_PROVIDER_INDEX_MAX_BYTES, XENIA_PROVIDER_MAX_INDEX_ENTRIES,
    XENIA_PROVIDER_MAX_MATCHED_FILES, XENIA_PROVIDER_MIN_REFRESH_SECONDS, XENIA_PROVIDER_NAME,
    XENIA_PROVIDER_TIMEOUT_SECONDS, XENIA_UPSTREAM_ATTRIBUTION, XENIA_UPSTREAM_LICENSE,
    XENIA_UPSTREAM_REPOSITORY, XeniaProviderDocument, XeniaProviderFetchError,
    XeniaProviderFetchErrorKind, XeniaProviderFetchOptions, XeniaProviderFetchResult,
    XeniaProviderFetchStatus, XeniaProviderResult, default_xenia_provider_cache_root,
    fetch_xenia_provider_patches, fetch_xenia_provider_patches_with_transport,
};
pub use xroar_local::{
    XROAR_EXECUTABLE_NAME, XROAR_FIRMWARE_DIRECTORY_ENV, XROAR_MACHINE_ENV, XRoarExecutable,
    XRoarExplicitProfile, XRoarFirmwareState, XRoarInstallationType, XRoarMachine, XRoarProfile,
    XRoarProfileDiscovery, XRoarProfileDiscoveryRoots, discover_xroar_profiles,
    resolve_xroar_native_launch_binding,
};

pub const BUILT_IN_SOURCE_ID: &str = "pcsx2-official-patches-tree";
pub const BUILT_IN_SOURCE_NAME: &str = "PCSX2 official patch repository metadata";
pub const BUILT_IN_SOURCE_URL: &str =
    "https://api.github.com/repos/PCSX2/pcsx2_patches/git/trees/main?recursive=1";
pub const BUILT_IN_SOURCE_PROVENANCE: &str = "PCSX2/pcsx2_patches official Git repository";
pub const BUILT_IN_SOURCE_LICENSE: &str =
    "Repository metadata only; upstream does not declare one repository-wide patch license";
pub const MAX_METADATA_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_METADATA_RECORDS: usize = 50_000;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_METADATA_STRING_BYTES: usize = 4 * 1024;
pub const METADATA_SCHEMA: &str = "github-git-tree-v1";

pub type Result<T> = std::result::Result<T, PatchManagerError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchManagerError {
    Network(String),
    RedirectRejected { status: u16 },
    ResponseTooLarge { limit: usize },
    MalformedMetadata(String),
    UnsupportedMetadata(String),
    Catalogue(String),
    Discovery(String),
}

impl fmt::Display for PatchManagerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(message) => write!(formatter, "metadata network error: {message}"),
            Self::RedirectRejected { status } => write!(
                formatter,
                "metadata redirect rejected (HTTP {status}); Phase 1 does not follow redirects"
            ),
            Self::ResponseTooLarge { limit } => write!(
                formatter,
                "metadata response exceeds the {limit}-byte Phase 1 limit"
            ),
            Self::MalformedMetadata(message) => {
                write!(formatter, "malformed PCSX2 metadata: {message}")
            }
            Self::UnsupportedMetadata(message) => {
                write!(formatter, "unsupported PCSX2 metadata: {message}")
            }
            Self::Catalogue(message) => write!(formatter, "read-only catalogue error: {message}"),
            Self::Discovery(message) => write!(formatter, "PCSX2 discovery error: {message}"),
        }
    }
}

impl std::error::Error for PatchManagerError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataFetch {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub verification: VerificationLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum VerificationLevel {
    TransportOnly,
}

impl VerificationLevel {
    pub fn explanation(self) -> &'static str {
        match self {
            Self::TransportOnly => {
                "HTTPS transport verified; downloaded metadata is not signed content"
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceSnapshot {
    pub id: &'static str,
    pub display_name: &'static str,
    pub endpoint: &'static str,
    pub provenance: &'static str,
    pub license_notice: &'static str,
    pub metadata_schema: &'static str,
    pub source_version: String,
    pub metadata_sha256: String,
    pub verification: VerificationLevel,
    pub verification_explanation: &'static str,
    pub freshness_explanation: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataSnapshot {
    pub source: SourceSnapshot,
    pub records: Vec<PatchMetadataRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PatchMetadataRecord {
    pub record_id: String,
    pub repository_path: String,
    pub patch_blob_id: String,
    pub title: Option<String>,
    pub platform: String,
    pub region: Option<String>,
    pub serial: Option<String>,
    pub executable_crc: Option<String>,
    pub metadata_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueGameEvidence {
    pub archive_id: i64,
    pub is_present: bool,
    pub display_name: String,
    pub normalized_name: String,
    pub platform: Option<String>,
    pub region: Option<String>,
    /// Present only when supplied by an approved catalogue identity field.
    /// Phase 1 never derives this from a filename.
    pub serial: Option<String>,
    /// Present only when supplied by an approved catalogue identity field.
    /// Phase 1 never computes this from game content.
    pub executable_crc: Option<String>,
}

impl From<&PersistedArchive> for CatalogueGameEvidence {
    fn from(archive: &PersistedArchive) -> Self {
        Self {
            archive_id: archive.id,
            is_present: archive.last_verified_missing_at.is_none(),
            display_name: archive.display_name.clone(),
            normalized_name: archive.normalized_name.clone(),
            platform: archive.platform.clone(),
            region: None,
            serial: None,
            executable_crc: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum MatchConfidence {
    NoMatch,
    Uncertain,
    Probable,
    Exact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum AdvisoryDisposition {
    Preview,
    MissingGame,
    NoInstallationCandidate,
    AmbiguousGame,
    AmbiguousInstallationCandidates,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GameMatch {
    pub confidence: MatchConfidence,
    pub catalogue_archive_ids: Vec<i64>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdvisoryPlanEntry {
    pub record: PatchMetadataRecord,
    pub disposition: AdvisoryDisposition,
    pub game_match: GameMatch,
    pub hypothetical_destinations: Vec<HypotheticalDestination>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdvisoryPlanSummary {
    pub metadata_records: usize,
    pub exact_matches: usize,
    pub probable_matches: usize,
    pub uncertain_matches: usize,
    pub ambiguous_matches: usize,
    pub missing_games: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdvisoryPatchPlan {
    pub format_version: u32,
    pub plan_id: String,
    pub executable: bool,
    pub source: SourceSnapshot,
    pub installation_candidates: Vec<InstallationCandidate>,
    pub entries: Vec<AdvisoryPlanEntry>,
    pub summary: AdvisoryPlanSummary,
}

#[derive(Debug, Deserialize)]
struct GitTreeDocument {
    sha: String,
    #[serde(default)]
    truncated: bool,
    tree: Vec<GitTreeEntry>,
}

#[derive(Debug, Deserialize)]
struct GitTreeEntry {
    path: String,
    #[serde(rename = "type")]
    entry_type: String,
    sha: String,
    size: Option<u64>,
}

pub fn fetch_built_in_metadata(fetcher: &dyn MetadataFetcher) -> Result<MetadataSnapshot> {
    let response = fetcher.fetch(BUILT_IN_SOURCE_URL)?;
    if (300..400).contains(&response.status) {
        return Err(PatchManagerError::RedirectRejected {
            status: response.status,
        });
    }
    if !(200..300).contains(&response.status) {
        return Err(PatchManagerError::Network(format!(
            "metadata server returned HTTP {}",
            response.status
        )));
    }
    if response.body.len() > MAX_METADATA_BYTES {
        return Err(PatchManagerError::ResponseTooLarge {
            limit: MAX_METADATA_BYTES,
        });
    }
    if !response.content_type.is_empty()
        && !response.content_type.contains("json")
        && !response.content_type.contains("github")
    {
        return Err(PatchManagerError::UnsupportedMetadata(format!(
            "unexpected content type {}",
            response.content_type
        )));
    }
    validate_json_depth(&response.body, MAX_JSON_DEPTH)?;

    let document: GitTreeDocument = serde_json::from_slice(&response.body)
        .map_err(|error| PatchManagerError::MalformedMetadata(error.to_string()))?;
    if document.truncated {
        return Err(PatchManagerError::UnsupportedMetadata(
            "the upstream Git tree response is truncated".to_string(),
        ));
    }
    validate_git_object_id("source version", &document.sha)?;
    if document.tree.len() > MAX_METADATA_RECORDS {
        return Err(PatchManagerError::UnsupportedMetadata(format!(
            "metadata contains {} entries; limit is {MAX_METADATA_RECORDS}",
            document.tree.len()
        )));
    }

    let metadata_hash = hex_sha256(&response.body);
    let mut records = Vec::new();
    let mut record_ids = BTreeSet::new();
    for entry in document.tree {
        if let Some(record) = git_tree_entry_to_record(entry)? {
            if !record_ids.insert(record.record_id.clone()) {
                return Err(PatchManagerError::MalformedMetadata(format!(
                    "duplicate patch record {}",
                    record.record_id
                )));
            }
            records.push(record);
        }
    }
    records.sort_by(|left, right| left.record_id.cmp(&right.record_id));
    let verification = response.verification;

    Ok(MetadataSnapshot {
        source: SourceSnapshot {
            id: BUILT_IN_SOURCE_ID,
            display_name: BUILT_IN_SOURCE_NAME,
            endpoint: BUILT_IN_SOURCE_URL,
            provenance: BUILT_IN_SOURCE_PROVENANCE,
            license_notice: BUILT_IN_SOURCE_LICENSE,
            metadata_schema: METADATA_SCHEMA,
            source_version: document.sha,
            metadata_sha256: metadata_hash,
            verification,
            verification_explanation: verification.explanation(),
            freshness_explanation: "No authenticated timestamp or monotonic version; first-seen replay cannot be detected",
        },
        records,
    })
}

fn git_tree_entry_to_record(entry: GitTreeEntry) -> Result<Option<PatchMetadataRecord>> {
    validate_metadata_string("repository path", &entry.path)?;
    validate_repository_path(&entry.path)?;
    validate_metadata_string("tree entry type", &entry.entry_type)?;
    validate_git_object_id("tree entry SHA", &entry.sha)?;
    if entry.entry_type != "blob"
        || !entry.path.starts_with("patches/")
        || !entry.path.ends_with(".pnach")
    {
        return Ok(None);
    }
    if entry
        .size
        .is_some_and(|size| size > MAX_METADATA_BYTES as u64)
    {
        return Err(PatchManagerError::UnsupportedMetadata(format!(
            "metadata advertises an oversized patch entry at {}",
            entry.path
        )));
    }
    let file_name = entry
        .path
        .strip_prefix("patches/")
        .filter(|name| !name.contains('/') && !name.contains('\\'))
        .ok_or_else(|| {
            PatchManagerError::UnsupportedMetadata(format!(
                "unsafe or nested patch metadata path {}",
                entry.path
            ))
        })?;
    let stem = file_name.strip_suffix(".pnach").ok_or_else(|| {
        PatchManagerError::MalformedMetadata("patch path lacks .pnach suffix".to_string())
    })?;
    let (serial, executable_crc) = pcsx2::parse_patch_identity(stem);
    Ok(Some(PatchMetadataRecord {
        record_id: entry.path.clone(),
        repository_path: entry.path,
        patch_blob_id: entry.sha,
        title: None,
        platform: "PS2".to_string(),
        region: None,
        serial,
        executable_crc,
        metadata_kind: "PCSX2 repository patch record".to_string(),
    }))
}

fn normalize_title(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn match_record<A: EmulatorAdapter>(
    adapter: &A,
    record: &PatchMetadataRecord,
    catalogue: &[CatalogueGameEvidence],
) -> (GameMatch, bool) {
    let mut candidates = Vec::<(MatchConfidence, i64, Vec<String>)>::new();
    let mut contradictions = Vec::new();
    let record_evidence = adapter.identity_evidence_from_record(record);
    for game in catalogue {
        if !game.is_present || game.platform.as_deref() != Some("PS2") {
            continue;
        }

        let catalogue_evidence = adapter.identity_evidence_from_catalogue(game);
        match matching::exact_tier_outcome(&record_evidence, &catalogue_evidence) {
            matching::ExactTierOutcome::Conflict(reasons) => {
                contradictions.extend(reasons);
                continue;
            }
            matching::ExactTierOutcome::Exact(reasons) => {
                candidates.push((MatchConfidence::Exact, game.archive_id, reasons));
                continue;
            }
            matching::ExactTierOutcome::NotApplicable => {}
        }

        if let Some(title) = &record.title {
            let title_matches = normalize_title(title) == normalize_title(&game.normalized_name);
            let region_compatible = match (&record.region, &game.region) {
                (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
                (Some(_), None) => false,
                _ => true,
            };
            if title_matches && region_compatible {
                candidates.push((
                    MatchConfidence::Probable,
                    game.archive_id,
                    vec!["normalized title and PS2 platform match".to_string()],
                ));
                continue;
            }
        }

        let display = game.display_name.to_ascii_uppercase();
        let filename_similarity = record
            .serial
            .as_ref()
            .is_some_and(|serial| display.contains(serial))
            || record
                .executable_crc
                .as_ref()
                .is_some_and(|crc| display.contains(crc));
        if filename_similarity {
            candidates.push((
                MatchConfidence::Uncertain,
                game.archive_id,
                vec![
                    "filename text contains a patch identifier; explicit review required"
                        .to_string(),
                ],
            ));
        }
    }

    let best = candidates
        .iter()
        .map(|candidate| candidate.0)
        .max()
        .unwrap_or(MatchConfidence::NoMatch);
    let best_candidates = candidates
        .into_iter()
        .filter(|candidate| candidate.0 == best)
        .collect::<Vec<_>>();
    let ambiguous = best != MatchConfidence::NoMatch && best_candidates.len() > 1;
    let mut ids = best_candidates
        .iter()
        .map(|candidate| candidate.1)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    let mut reasons = best_candidates
        .iter()
        .flat_map(|candidate| candidate.2.iter().cloned())
        .collect::<Vec<_>>();
    if best == MatchConfidence::NoMatch {
        reasons.extend(contradictions);
    }
    reasons.sort();
    reasons.dedup();
    if best == MatchConfidence::NoMatch {
        reasons.push("no compatible catalogue identity evidence".to_string());
    }
    if ambiguous {
        reasons.push("multiple catalogue archives share the strongest evidence".to_string());
    }
    (
        GameMatch {
            confidence: best,
            catalogue_archive_ids: ids,
            reasons,
        },
        ambiguous,
    )
}

pub fn build_advisory_plan<A: EmulatorAdapter>(
    adapter: &A,
    snapshot: MetadataSnapshot,
    installation_candidates: Vec<InstallationCandidate>,
    catalogue: &[CatalogueGameEvidence],
) -> AdvisoryPatchPlan {
    let installation_ambiguity = installation_candidates.len() > 1;
    let missing_emulator_candidate = installation_candidates.is_empty();
    let entries = snapshot
        .records
        .iter()
        .cloned()
        .map(|record| {
            let (game_match, ambiguous_game) = match_record(adapter, &record, catalogue);
            let disposition = if missing_emulator_candidate {
                AdvisoryDisposition::NoInstallationCandidate
            } else if installation_ambiguity {
                AdvisoryDisposition::AmbiguousInstallationCandidates
            } else if ambiguous_game {
                AdvisoryDisposition::AmbiguousGame
            } else if game_match.confidence == MatchConfidence::NoMatch {
                AdvisoryDisposition::MissingGame
            } else {
                AdvisoryDisposition::Preview
            };
            let hypothetical_destinations = match adapter.hypothetical_relative_path(&record) {
                Some(relative_path) => installation_candidates
                    .iter()
                    .map(|installation| HypotheticalDestination {
                        candidate_kind: installation.kind.clone(),
                        relative_path: relative_path.clone(),
                        display_path: installation
                            .data_root
                            .join(&relative_path)
                            .to_string_lossy()
                            .into_owned(),
                        hypothetical: true,
                    })
                    .collect(),
                None => Vec::new(),
            };
            let mut reasons = game_match.reasons.clone();
            reasons.push("metadata preview only; no PNACH content was downloaded".to_string());
            if installation_ambiguity {
                reasons.push(
                    "multiple standard-path PCSX2 candidates were found; none was selected"
                        .to_string(),
                );
            }
            if missing_emulator_candidate {
                reasons.push(
                    "no supported standard-path PCSX2 candidate was found; this does not prove PCSX2 is absent"
                        .to_string(),
                );
            }
            AdvisoryPlanEntry {
                record,
                disposition,
                game_match,
                hypothetical_destinations,
                reasons,
            }
        })
        .collect::<Vec<_>>();

    let summary = AdvisoryPlanSummary {
        metadata_records: entries.len(),
        exact_matches: entries
            .iter()
            .filter(|entry| entry.game_match.confidence == MatchConfidence::Exact)
            .count(),
        probable_matches: entries
            .iter()
            .filter(|entry| entry.game_match.confidence == MatchConfidence::Probable)
            .count(),
        uncertain_matches: entries
            .iter()
            .filter(|entry| entry.game_match.confidence == MatchConfidence::Uncertain)
            .count(),
        ambiguous_matches: entries
            .iter()
            .filter(|entry| entry.disposition == AdvisoryDisposition::AmbiguousGame)
            .count(),
        missing_games: entries
            .iter()
            .filter(|entry| entry.game_match.confidence == MatchConfidence::NoMatch)
            .count(),
    };
    let plan_id = compute_plan_id(&snapshot.source, &installation_candidates, &entries);

    AdvisoryPatchPlan {
        format_version: 1,
        plan_id,
        executable: false,
        source: snapshot.source,
        installation_candidates,
        entries,
        summary,
    }
}

fn compute_plan_id(
    source: &SourceSnapshot,
    candidates: &[InstallationCandidate],
    entries: &[AdvisoryPlanEntry],
) -> String {
    let mut hasher = Sha256::new();
    hash_field(&mut hasher, b"archivefs-advisory-plan-v1");
    for value in [
        source.id,
        source.endpoint,
        source.metadata_schema,
        &source.source_version,
        &source.metadata_sha256,
    ] {
        hash_field(&mut hasher, value.as_bytes());
    }
    hash_field(&mut hasher, verification_tag(source.verification));
    for candidate in candidates {
        hash_candidate_kind(&mut hasher, &candidate.kind);
        hash_field(
            &mut hasher,
            candidate.data_root.as_os_str().as_encoded_bytes(),
        );
        hash_field(&mut hasher, candidate.provenance.as_bytes());
        hash_optional_string(&mut hasher, candidate.detected_version.as_deref());
    }
    for entry in entries {
        for value in [
            &entry.record.record_id,
            &entry.record.repository_path,
            &entry.record.patch_blob_id,
            &entry.record.platform,
            &entry.record.metadata_kind,
        ] {
            hash_field(&mut hasher, value.as_bytes());
        }
        for value in [
            entry.record.title.as_deref(),
            entry.record.region.as_deref(),
            entry.record.serial.as_deref(),
            entry.record.executable_crc.as_deref(),
        ] {
            hash_optional_string(&mut hasher, value);
        }
        hash_field(&mut hasher, disposition_tag(entry.disposition));
        hash_field(&mut hasher, confidence_tag(entry.game_match.confidence));
        for archive_id in &entry.game_match.catalogue_archive_ids {
            hash_field(&mut hasher, &archive_id.to_le_bytes());
        }
        for destination in &entry.hypothetical_destinations {
            hash_candidate_kind(&mut hasher, &destination.candidate_kind);
            hash_field(&mut hasher, destination.relative_path.as_bytes());
        }
    }
    encode_hex(&hasher.finalize())
}

fn hash_optional_string(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(value) => {
            hash_field(hasher, b"some");
            hash_field(hasher, value.as_bytes());
        }
        None => hash_field(hasher, b"none"),
    }
}

fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// Hashes a neutral candidate `kind` string ("Native"/"Flatpak") the same
/// way the pre-extraction `candidate_kind_tag` hashed the old
/// `Pcsx2CandidateKind` enum - lowercased, so `plan_id` is byte-identical
/// before and after this extraction for every kind PCSX2 produces today.
/// Adapter-neutral: it makes no assumption about which kind strings exist.
fn hash_candidate_kind(hasher: &mut Sha256, kind: &str) {
    hash_field(hasher, kind.to_ascii_lowercase().as_bytes());
}

fn disposition_tag(disposition: AdvisoryDisposition) -> &'static [u8] {
    match disposition {
        AdvisoryDisposition::Preview => b"preview",
        AdvisoryDisposition::MissingGame => b"missing-game",
        AdvisoryDisposition::NoInstallationCandidate => b"no-installation-candidate",
        AdvisoryDisposition::AmbiguousGame => b"ambiguous-game",
        AdvisoryDisposition::AmbiguousInstallationCandidates => {
            b"ambiguous-installation-candidates"
        }
        AdvisoryDisposition::Unsupported => b"unsupported",
    }
}

fn confidence_tag(confidence: MatchConfidence) -> &'static [u8] {
    match confidence {
        MatchConfidence::NoMatch => b"no-match",
        MatchConfidence::Uncertain => b"uncertain",
        MatchConfidence::Probable => b"probable",
        MatchConfidence::Exact => b"exact",
    }
}

fn verification_tag(verification: VerificationLevel) -> &'static [u8] {
    match verification {
        VerificationLevel::TransportOnly => b"transport-only",
    }
}

pub fn load_catalogue_evidence_read_only(path: &Path) -> Result<Vec<CatalogueGameEvidence>> {
    let database = Database::open_read_only(path)
        .map_err(|error| PatchManagerError::Catalogue(error.to_string()))?;
    let archives = crate::record_standing::load_current_archives(&database, path)
        .map_err(|error| PatchManagerError::Catalogue(error.to_string()))?;
    database
        .close()
        .map_err(|error| PatchManagerError::Catalogue(error.to_string()))?;
    let evidence = archives
        .iter()
        .map(CatalogueGameEvidence::from)
        .collect::<Vec<_>>();
    for game in &evidence {
        validate_catalogue_evidence(game)?;
    }
    Ok(evidence)
}

fn validate_catalogue_evidence(game: &CatalogueGameEvidence) -> Result<()> {
    validate_metadata_string("catalogue display name", &game.display_name)?;
    validate_metadata_string("catalogue normalized name", &game.normalized_name)?;
    if let Some(platform) = &game.platform {
        validate_metadata_string("catalogue platform", platform)?;
    }
    if let Some(region) = &game.region {
        validate_metadata_string("catalogue region", region)?;
    }
    if let Some(serial) = &game.serial {
        validate_metadata_string("catalogue serial", serial)?;
    }
    if let Some(crc) = &game.executable_crc {
        validate_metadata_string("catalogue executable CRC", crc)?;
    }
    Ok(())
}

pub fn preview_pcsx2_metadata<F: ReadOnlyFilesystem>(
    fetcher: &dyn MetadataFetcher,
    adapter: &ReadOnlyPcsx2Adapter<F>,
    catalogue_path: &Path,
) -> Result<AdvisoryPatchPlan> {
    let snapshot = fetch_built_in_metadata(fetcher)?;
    let installation_candidates = adapter.discover_installations()?;
    let catalogue = load_catalogue_evidence_read_only(catalogue_path)?;
    Ok(build_advisory_plan(
        adapter,
        snapshot,
        installation_candidates,
        &catalogue,
    ))
}

fn validate_metadata_string(field: &str, value: &str) -> Result<()> {
    if value.len() > MAX_METADATA_STRING_BYTES {
        return Err(PatchManagerError::UnsupportedMetadata(format!(
            "{field} exceeds the {MAX_METADATA_STRING_BYTES}-byte string limit"
        )));
    }
    if value.contains('\0') {
        return Err(PatchManagerError::MalformedMetadata(format!(
            "{field} contains a NUL byte"
        )));
    }
    Ok(())
}

fn validate_git_object_id(field: &str, value: &str) -> Result<()> {
    validate_metadata_string(field, value)?;
    if value.len() != 40 || !value.chars().all(|character| character.is_ascii_hexdigit()) {
        return Err(PatchManagerError::MalformedMetadata(format!(
            "{field} is not a supported Git object ID"
        )));
    }
    Ok(())
}

fn validate_repository_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|component| component.is_empty() || matches!(component, "." | ".."))
    {
        return Err(PatchManagerError::UnsupportedMetadata(format!(
            "unsafe repository path {path:?}"
        )));
    }
    Ok(())
}

fn validate_json_depth(bytes: &[u8], max_depth: usize) -> Result<()> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match *byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > max_depth {
                    return Err(PatchManagerError::UnsupportedMetadata(format!(
                        "JSON nesting exceeds the depth limit of {max_depth}"
                    )));
                }
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1).ok_or_else(|| {
                    PatchManagerError::MalformedMetadata(
                        "JSON contains an unmatched closing delimiter".to_string(),
                    )
                })?;
            }
            _ => {}
        }
    }
    if in_string || depth != 0 {
        return Err(PatchManagerError::MalformedMetadata(
            "JSON document is incomplete".to_string(),
        ));
    }
    Ok(())
}

fn hex_sha256(bytes: &[u8]) -> String {
    encode_hex(&Sha256::digest(bytes))
}

fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;

    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut encoded, "{byte:02x}").expect("writing to a String cannot fail");
    }
    encoded
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    struct StaticFetcher {
        response: MetadataFetch,
    }

    impl MetadataFetcher for StaticFetcher {
        fn fetch(&self, _url: &str) -> Result<MetadataFetch> {
            Ok(self.response.clone())
        }
    }

    fn fetcher(body: &[u8]) -> StaticFetcher {
        StaticFetcher {
            response: MetadataFetch {
                status: 200,
                content_type: "application/json".to_string(),
                body: body.to_vec(),
                verification: VerificationLevel::TransportOnly,
            },
        }
    }

    fn snapshot_with(record: PatchMetadataRecord) -> MetadataSnapshot {
        MetadataSnapshot {
            source: SourceSnapshot {
                id: BUILT_IN_SOURCE_ID,
                display_name: BUILT_IN_SOURCE_NAME,
                endpoint: BUILT_IN_SOURCE_URL,
                provenance: BUILT_IN_SOURCE_PROVENANCE,
                license_notice: BUILT_IN_SOURCE_LICENSE,
                metadata_schema: METADATA_SCHEMA,
                source_version: "version".to_string(),
                metadata_sha256: "hash".to_string(),
                verification: VerificationLevel::TransportOnly,
                verification_explanation: VerificationLevel::TransportOnly.explanation(),
                freshness_explanation: "No authenticated timestamp or monotonic version; first-seen replay cannot be detected",
            },
            records: vec![record],
        }
    }

    fn record() -> PatchMetadataRecord {
        PatchMetadataRecord {
            record_id: "patches/SLUS-20312_A1B2C3D4.pnach".to_string(),
            repository_path: "patches/SLUS-20312_A1B2C3D4.pnach".to_string(),
            patch_blob_id: "blob".to_string(),
            title: Some("Example Game".to_string()),
            platform: "PS2".to_string(),
            region: Some("NTSC-U".to_string()),
            serial: Some("SLUS-20312".to_string()),
            executable_crc: Some("A1B2C3D4".to_string()),
            metadata_kind: "synthetic matcher fixture".to_string(),
        }
    }

    fn game(id: i64) -> CatalogueGameEvidence {
        CatalogueGameEvidence {
            archive_id: id,
            is_present: true,
            display_name: "Example Game".to_string(),
            normalized_name: "examplegame".to_string(),
            platform: Some("PS2".to_string()),
            region: Some("NTSC-U".to_string()),
            serial: Some("SLUS-20312".to_string()),
            executable_crc: Some("A1B2C3D4".to_string()),
        }
    }

    fn installation() -> InstallationCandidate {
        InstallationCandidate {
            adapter_id: "pcsx2",
            kind: "Native".to_string(),
            data_root: PathBuf::from("/home/test/.config/PCSX2"),
            provenance: "test",
            discovery_confidence: DiscoveryConfidence::StandardPathCandidate,
            detected_version: None,
            mutation_readiness: "NotEvaluated",
        }
    }

    /// An adapter instance for tests that exercise shared matching/planning
    /// logic directly (never calling `.discover()`/`.discover_installations()`,
    /// so these placeholder roots are never actually read).
    fn test_adapter() -> ReadOnlyPcsx2Adapter<HostReadOnlyFilesystem> {
        ReadOnlyPcsx2Adapter::new(
            HostReadOnlyFilesystem,
            Pcsx2DiscoveryRoots {
                home: PathBuf::from("/unused-in-tests"),
                xdg_config_home: PathBuf::from("/unused-in-tests/.config"),
            },
        )
    }

    #[test]
    fn matcher_exact_identity_requires_all_declared_exact_identifiers() {
        let plan = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[game(7)],
        );

        assert_eq!(
            plan.entries[0].game_match.confidence,
            MatchConfidence::Exact
        );
        assert_eq!(plan.entries[0].game_match.catalogue_archive_ids, vec![7]);
        assert!(!plan.executable);

        let mut crc_missing = game(8);
        crc_missing.executable_crc = None;
        let plan = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[crc_missing],
        );
        assert_ne!(
            plan.entries[0].game_match.confidence,
            MatchConfidence::Exact
        );
    }

    #[test]
    fn duplicate_exact_identity_is_ambiguous_not_actionable() {
        let plan = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[game(7), game(8)],
        );

        assert_eq!(
            plan.entries[0].disposition,
            AdvisoryDisposition::AmbiguousGame
        );
        assert_eq!(plan.entries[0].game_match.catalogue_archive_ids, vec![7, 8]);
    }

    #[test]
    fn multiple_installation_candidates_remain_blocked_and_distinct() {
        let native = installation();
        let mut flatpak = installation();
        flatpak.kind = "Flatpak".to_string();
        flatpak.data_root = PathBuf::from("/home/test/.var/app/net.pcsx2.PCSX2/config/PCSX2");
        let plan = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![native, flatpak],
            &[game(7)],
        );

        assert_eq!(
            plan.entries[0].disposition,
            AdvisoryDisposition::AmbiguousInstallationCandidates
        );
        assert_eq!(plan.installation_candidates.len(), 2);
        assert_eq!(plan.entries[0].hypothetical_destinations.len(), 2);
    }

    #[test]
    fn conflicting_exact_identity_cannot_fall_back_to_title_matching() {
        let mut conflicting = game(7);
        conflicting.executable_crc = Some("FFFFFFFF".to_string());
        let plan = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[conflicting],
        );

        assert_eq!(
            plan.entries[0].game_match.confidence,
            MatchConfidence::NoMatch
        );
        assert!(
            plan.entries[0]
                .game_match
                .reasons
                .iter()
                .any(|reason| reason.contains("conflicts"))
        );
    }

    #[test]
    fn incompatible_catalogue_has_no_match() {
        let mut incompatible = game(7);
        incompatible.platform = Some("PS3".to_string());
        let plan = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[incompatible],
        );

        assert_eq!(
            plan.entries[0].game_match.confidence,
            MatchConfidence::NoMatch
        );
        assert_eq!(
            plan.entries[0].disposition,
            AdvisoryDisposition::MissingGame
        );
    }

    #[test]
    fn domain_matcher_classifies_synthetic_title_and_filename_evidence_conservatively() {
        let mut probable_game = game(7);
        probable_game.serial = None;
        probable_game.executable_crc = None;
        let probable = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[probable_game],
        );
        assert_eq!(
            probable.entries[0].game_match.confidence,
            MatchConfidence::Probable
        );

        let mut uncertain_game = game(8);
        uncertain_game.display_name = "Unknown SLUS-20312 dump".to_string();
        uncertain_game.normalized_name = "unknown".to_string();
        uncertain_game.region = None;
        uncertain_game.serial = None;
        uncertain_game.executable_crc = None;
        let uncertain = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[uncertain_game],
        );
        assert_eq!(
            uncertain.entries[0].game_match.confidence,
            MatchConfidence::Uncertain
        );
    }

    #[test]
    fn malformed_metadata_is_rejected() {
        let error = fetch_built_in_metadata(&fetcher(br#"{"sha":"x","tree":[}"#)).unwrap_err();
        assert!(matches!(error, PatchManagerError::MalformedMetadata(_)));
    }

    #[test]
    fn oversized_response_is_rejected_before_parsing() {
        let body = vec![b' '; MAX_METADATA_BYTES + 1];
        let error = fetch_built_in_metadata(&fetcher(&body)).unwrap_err();
        assert!(matches!(error, PatchManagerError::ResponseTooLarge { .. }));
    }

    #[test]
    fn redirects_are_rejected() {
        let fetcher = StaticFetcher {
            response: MetadataFetch {
                status: 302,
                content_type: "text/html".to_string(),
                body: Vec::new(),
                verification: VerificationLevel::TransportOnly,
            },
        };
        let error = fetch_built_in_metadata(&fetcher).unwrap_err();
        assert_eq!(error, PatchManagerError::RedirectRejected { status: 302 });
    }

    #[test]
    fn duplicate_identity_fields_are_rejected() {
        let body = br#"{
            "sha":"first",
            "sha":"second",
            "truncated":false,
            "tree":[]
        }"#;
        let error = fetch_built_in_metadata(&fetcher(body)).unwrap_err();
        assert!(matches!(error, PatchManagerError::MalformedMetadata(_)));
    }

    #[test]
    fn unsafe_repository_paths_are_rejected_not_rendered() {
        let body = br#"{
            "sha":"0123456789abcdef0123456789abcdef01234567",
            "truncated":false,
            "tree":[{"path":"patches/../escape.pnach","type":"blob","sha":"2222222222222222222222222222222222222222","size":42}]
        }"#;
        let error = fetch_built_in_metadata(&fetcher(body)).unwrap_err();
        assert!(matches!(error, PatchManagerError::UnsupportedMetadata(_)));
    }

    #[test]
    fn duplicate_patch_records_are_rejected() {
        let body = br#"{
            "sha":"0123456789abcdef0123456789abcdef01234567",
            "truncated":false,
            "tree":[
                {"path":"patches/12345678.pnach","type":"blob","sha":"2222222222222222222222222222222222222222","size":42},
                {"path":"patches/12345678.pnach","type":"blob","sha":"2222222222222222222222222222222222222222","size":42}
            ]
        }"#;
        let error = fetch_built_in_metadata(&fetcher(body)).unwrap_err();
        assert!(matches!(error, PatchManagerError::MalformedMetadata(_)));
    }

    #[test]
    fn official_tree_shape_yields_metadata_without_fetching_patch_content() {
        let body = br#"{
            "sha":"0123456789abcdef0123456789abcdef01234567",
            "truncated":false,
            "tree":[
                {"path":"README.md","type":"blob","sha":"1111111111111111111111111111111111111111","size":10,"url":"https://ignored.invalid/readme"},
                {"path":"patches/SLUS-20312_A1B2C3D4.pnach","type":"blob","sha":"2222222222222222222222222222222222222222","size":42,"url":"https://ignored.invalid/artifact"}
            ]
        }"#;
        let snapshot = fetch_built_in_metadata(&fetcher(body)).unwrap();

        assert_eq!(snapshot.records.len(), 1);
        assert_eq!(snapshot.records[0].serial.as_deref(), Some("SLUS-20312"));
        assert_eq!(
            snapshot.records[0].executable_crc.as_deref(),
            Some("A1B2C3D4")
        );
        assert_eq!(
            snapshot.source.verification,
            VerificationLevel::TransportOnly
        );
    }

    #[test]
    fn excessive_json_depth_is_rejected() {
        let mut body = String::from("{\"sha\":\"x\",\"tree\":");
        body.push_str(&"[".repeat(MAX_JSON_DEPTH));
        body.push_str(&"]".repeat(MAX_JSON_DEPTH));
        body.push('}');
        let error = fetch_built_in_metadata(&fetcher(body.as_bytes())).unwrap_err();
        assert!(matches!(error, PatchManagerError::UnsupportedMetadata(_)));
    }

    #[test]
    fn catalogue_rows_do_not_gain_exact_identity_from_filenames() {
        let archive = PersistedArchive {
            id: 3,
            source_folder_id: 1,
            relative_path: PathBuf::from("SLUS-20312_A1B2C3D4.iso"),
            absolute_path: PathBuf::from("/games/SLUS-20312_A1B2C3D4.iso"),
            archive_kind: "iso".to_string(),
            display_name: "SLUS-20312_A1B2C3D4".to_string(),
            normalized_name: "slus20312a1b2c3d4".to_string(),
            size_bytes: None,
            modified_time_unix_seconds: None,
            platform: Some("PS2".to_string()),
            platform_source: Some("automatic".to_string()),
            last_known_health: "present".to_string(),
            last_seen_at: "2026-01-01T00:00:00Z".to_string(),
            last_verified_missing_at: None,
            identity_report: None,
        };
        let evidence = CatalogueGameEvidence::from(&archive);
        assert_eq!(evidence.serial, None);
        assert_eq!(evidence.executable_crc, None);
        let plan = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[evidence],
        );
        assert_eq!(
            plan.entries[0].game_match.confidence,
            MatchConfidence::Uncertain
        );
    }

    #[test]
    fn preview_does_not_change_fixture_paths_or_catalogue_bytes() {
        let root = std::env::temp_dir().join(format!(
            "archivefs-patch-preview-no-write-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let native_root = home.join(".config/PCSX2");
        fs::create_dir_all(&native_root).unwrap();
        let catalogue_path = root.join("library.sqlite3");
        Database::open_or_create(&catalogue_path)
            .unwrap()
            .close()
            .unwrap();
        let before_database = fs::read(&catalogue_path).unwrap();
        let before_entries = tree_entries(&root);
        let adapter = ReadOnlyPcsx2Adapter::new(
            HostReadOnlyFilesystem,
            Pcsx2DiscoveryRoots {
                home,
                xdg_config_home: native_root.parent().unwrap().to_path_buf(),
            },
        );
        let body = br#"{
            "sha":"0123456789abcdef0123456789abcdef01234567",
            "truncated":false,
            "tree":[{"path":"patches/1234ABCD.pnach","type":"blob","sha":"2222222222222222222222222222222222222222","size":42}]
        }"#;

        let plan = preview_pcsx2_metadata(&fetcher(body), &adapter, &catalogue_path).unwrap();

        assert!(!plan.executable);
        assert_eq!(tree_entries(&root), before_entries);
        assert_eq!(fs::read(&catalogue_path).unwrap(), before_database);
        assert!(!native_root.join("patches").exists());
        assert!(!native_root.join("cheats").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn missing_catalogue_rows_do_not_match_patch_metadata() {
        let mut missing = game(7);
        missing.is_present = false;
        let plan = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[missing],
        );

        assert_eq!(
            plan.entries[0].game_match.confidence,
            MatchConfidence::NoMatch
        );
        assert!(plan.entries[0].game_match.catalogue_archive_ids.is_empty());
    }

    #[test]
    fn oversized_catalogue_identity_text_is_rejected() {
        let mut evidence = game(7);
        evidence.display_name = "x".repeat(MAX_METADATA_STRING_BYTES + 1);

        assert!(matches!(
            validate_catalogue_evidence(&evidence),
            Err(PatchManagerError::UnsupportedMetadata(_))
        ));
    }

    #[test]
    fn plan_id_ignores_presentation_only_reason_and_display_path_text() {
        let snapshot = snapshot_with(record());
        let source = snapshot.source.clone();
        let candidates = vec![installation()];
        let plan = build_advisory_plan(&test_adapter(), snapshot, candidates.clone(), &[game(7)]);
        let mut presentation_changed = plan.entries.clone();
        presentation_changed[0]
            .reasons
            .push("different presentation".to_string());
        presentation_changed[0].hypothetical_destinations[0].display_path =
            "different display text".to_string();

        assert_eq!(
            plan.plan_id,
            compute_plan_id(&source, &candidates, &presentation_changed)
        );
    }

    #[test]
    fn advisory_patch_plan_json_preserves_the_pre_extraction_kind_string_shape() {
        let plan = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[game(7)],
        );

        let json = serde_json::to_value(&plan).unwrap();
        // Pre-extraction, `installation_candidates[].kind` serialized as a
        // plain JSON string via the derived enum tag (`"Native"`); the
        // post-extraction neutral `String` field must produce the exact
        // same JSON shape and value, not a nested object or a different
        // case.
        assert_eq!(json["installation_candidates"][0]["kind"], "Native");
        assert!(json["installation_candidates"][0]["kind"].is_string());
        assert_eq!(
            json["entries"][0]["hypothetical_destinations"][0]["candidate_kind"],
            "Native"
        );
    }

    #[test]
    fn plan_id_is_deterministic_across_repeated_calls_with_identical_inputs() {
        let first = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[game(7)],
        );
        let second = build_advisory_plan(
            &test_adapter(),
            snapshot_with(record()),
            vec![installation()],
            &[game(7)],
        );

        assert_eq!(first.plan_id, second.plan_id);
        assert!(!first.plan_id.is_empty());
    }

    #[test]
    fn preview_never_migrates_or_changes_the_catalogue_schema_version() {
        let root = std::env::temp_dir().join(format!(
            "archivefs-patch-preview-no-migration-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let native_root = home.join(".config/PCSX2");
        fs::create_dir_all(&native_root).unwrap();
        let catalogue_path = root.join("library.sqlite3");
        Database::open_or_create(&catalogue_path)
            .unwrap()
            .close()
            .unwrap();
        let schema_before = Database::open_read_only(&catalogue_path)
            .unwrap()
            .schema_version()
            .unwrap();
        assert_eq!(schema_before, crate::latest_schema_version());

        let adapter = ReadOnlyPcsx2Adapter::new(
            HostReadOnlyFilesystem,
            Pcsx2DiscoveryRoots {
                home,
                xdg_config_home: native_root.parent().unwrap().to_path_buf(),
            },
        );
        let body = br#"{
            "sha":"0123456789abcdef0123456789abcdef01234567",
            "truncated":false,
            "tree":[]
        }"#;
        let _ = preview_pcsx2_metadata(&fetcher(body), &adapter, &catalogue_path).unwrap();

        let schema_after = Database::open_read_only(&catalogue_path)
            .unwrap()
            .schema_version()
            .unwrap();
        assert_eq!(schema_after, schema_before);
        let _ = fs::remove_dir_all(root);
    }

    // ---- Fixed pre-extraction plan-ID regression fixture ----
    //
    // These exact values, and the three `GOLDEN_*_PLAN_ID` hashes below,
    // were produced by literally re-running the pre-extraction
    // `compute_plan_id`/`build_advisory_plan`/`candidate_kind_tag`
    // implementation from commit 52d6ef5 (copied verbatim into a
    // standalone throwaway harness, never committed) against this exact
    // fixed scenario. They are not merely "the same value the current
    // code produces twice" - they anchor the current code's plan IDs to
    // what history actually produced, so a change to field order, hashed
    // bytes, or candidate-kind casing would be caught even if it happened
    // to be internally self-consistent.

    fn golden_source() -> SourceSnapshot {
        SourceSnapshot {
            id: "golden-source-id",
            display_name: "Golden Source",
            endpoint: "https://golden.invalid/endpoint",
            provenance: "golden provenance",
            license_notice: "golden license",
            metadata_schema: "golden-schema-v1",
            source_version: "golden-version".to_string(),
            metadata_sha256: "golden-metadata-hash".to_string(),
            verification: VerificationLevel::TransportOnly,
            verification_explanation: "golden verification explanation",
            freshness_explanation: "golden freshness explanation",
        }
    }

    fn golden_record() -> PatchMetadataRecord {
        PatchMetadataRecord {
            record_id: "patches/GOLD-00001_DEADBEEF.pnach".to_string(),
            repository_path: "patches/GOLD-00001_DEADBEEF.pnach".to_string(),
            patch_blob_id: "golden-blob-id".to_string(),
            title: None,
            platform: "PS2".to_string(),
            region: None,
            serial: Some("GOLD-00001".to_string()),
            executable_crc: Some("DEADBEEF".to_string()),
            metadata_kind: "golden fixture".to_string(),
        }
    }

    fn golden_native() -> InstallationCandidate {
        InstallationCandidate {
            adapter_id: "pcsx2",
            kind: "Native".to_string(),
            data_root: PathBuf::from("/golden/home/.config/PCSX2"),
            provenance: "golden native provenance",
            discovery_confidence: DiscoveryConfidence::StandardPathCandidate,
            detected_version: None,
            mutation_readiness: "NotEvaluated",
        }
    }

    fn golden_flatpak() -> InstallationCandidate {
        InstallationCandidate {
            adapter_id: "pcsx2",
            kind: "Flatpak".to_string(),
            data_root: PathBuf::from("/golden/home/.var/app/net.pcsx2.PCSX2/config/PCSX2"),
            provenance: "golden flatpak provenance",
            discovery_confidence: DiscoveryConfidence::StandardPathCandidate,
            detected_version: None,
            mutation_readiness: "NotEvaluated",
        }
    }

    fn golden_snapshot() -> MetadataSnapshot {
        MetadataSnapshot {
            source: golden_source(),
            records: vec![golden_record()],
        }
    }

    const GOLDEN_NATIVE_ONLY_PLAN_ID: &str =
        "1cf5adde6763fe1a7f1573d9b02c7de184728a43a4103ce11c8aa41ac4dadbf0";
    const GOLDEN_FLATPAK_ONLY_PLAN_ID: &str =
        "1fa5bfc287c3e870aa162ee3d5bdf762e694ad54f8f14a28e6ff233159750bb4";
    const GOLDEN_NATIVE_PLUS_FLATPAK_PLAN_ID: &str =
        "09ef31b00d2b1e65ff86dd17e8a39d8498cf5796f16dccd6e1a2938b44f99af1";

    #[test]
    fn plan_id_matches_the_pre_extraction_hash_for_a_native_candidate() {
        let plan = build_advisory_plan(
            &test_adapter(),
            golden_snapshot(),
            vec![golden_native()],
            &[],
        );
        assert_eq!(plan.plan_id, GOLDEN_NATIVE_ONLY_PLAN_ID);
    }

    #[test]
    fn plan_id_matches_the_pre_extraction_hash_for_a_flatpak_candidate() {
        let plan = build_advisory_plan(
            &test_adapter(),
            golden_snapshot(),
            vec![golden_flatpak()],
            &[],
        );
        assert_eq!(plan.plan_id, GOLDEN_FLATPAK_ONLY_PLAN_ID);
    }

    #[test]
    fn plan_id_matches_the_pre_extraction_hash_for_native_plus_flatpak_candidates() {
        let plan = build_advisory_plan(
            &test_adapter(),
            golden_snapshot(),
            vec![golden_native(), golden_flatpak()],
            &[],
        );
        assert_eq!(plan.plan_id, GOLDEN_NATIVE_PLUS_FLATPAK_PLAN_ID);
    }

    #[test]
    fn installation_candidate_json_has_exactly_the_pre_extraction_key_set() {
        let plan = build_advisory_plan(
            &test_adapter(),
            golden_snapshot(),
            vec![golden_native()],
            &[],
        );
        let json = serde_json::to_value(&plan).unwrap();

        let mut candidate_keys: Vec<String> = json["installation_candidates"][0]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        candidate_keys.sort();
        assert_eq!(
            candidate_keys,
            vec![
                "data_root",
                "detected_version",
                "discovery_confidence",
                "kind",
                "mutation_readiness",
                "provenance",
            ],
            "installation_candidates[] must serialize exactly the pre-extraction \
             Pcsx2InstallationCandidate field set - no adapter_id or other new key"
        );

        let mut destination_keys: Vec<String> = json["entries"][0]["hypothetical_destinations"][0]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        destination_keys.sort();
        assert_eq!(
            destination_keys,
            vec![
                "candidate_kind",
                "display_path",
                "hypothetical",
                "relative_path"
            ],
            "hypothetical_destinations[] must serialize exactly the pre-extraction \
             HypotheticalPnachDestination field set"
        );
    }

    #[test]
    fn build_advisory_plan_preserves_whatever_candidate_order_it_is_given() {
        // `build_advisory_plan` itself never sorts its
        // `installation_candidates` argument - ordering is entirely the
        // caller's responsibility. In production that caller is
        // `ReadOnlyPcsx2Adapter::discover_installations`, proven to yield
        // Native before Flatpak by
        // `discover_installations_yields_native_before_flatpak_when_both_exist`
        // in `pcsx2.rs`. This test only proves the plan is a faithful,
        // order-preserving projection of whatever it was given - passing
        // Flatpak first here deliberately, to prove this function is not
        // silently re-sorting behind the scenes.
        let plan = build_advisory_plan(
            &test_adapter(),
            golden_snapshot(),
            vec![golden_flatpak(), golden_native()],
            &[],
        );

        assert_eq!(plan.installation_candidates[0].kind, "Flatpak");
        assert_eq!(plan.installation_candidates[1].kind, "Native");
        assert_eq!(
            plan.entries[0].hypothetical_destinations[0].candidate_kind,
            "Flatpak"
        );
        assert_eq!(
            plan.entries[0].hypothetical_destinations[1].candidate_kind,
            "Native"
        );
    }

    fn tree_entries(root: &Path) -> Vec<PathBuf> {
        fn visit(root: &Path, current: &Path, entries: &mut Vec<PathBuf>) {
            let mut children = fs::read_dir(current)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>();
            children.sort();
            for child in children {
                entries.push(child.strip_prefix(root).unwrap().to_path_buf());
                if child.is_dir() {
                    visit(root, &child, entries);
                }
            }
        }

        let mut entries = Vec::new();
        visit(root, root, &mut entries);
        entries
    }
}
