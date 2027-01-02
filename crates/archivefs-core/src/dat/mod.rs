//! Provider-neutral DAT catalogue parsing and read-only audit.
//!
//! A DAT ("datafile") catalogue is a list of known ROM dumps published by
//! preservation communities such as No-Intro, Redump, and TOSEC. This module
//! parses DAT files in both Logiqx XML and ClrMamePro text formats, indexes
//! their contents for fast lookup, and provides a read-only audit that
//! compares known hashes against the catalogue.
//!
//! # Design
//!
//! 1. **Provider-agnostic model.** Every DAT entry maps to the same
//!    `DatGameEntry`/`DatRomEntry` shape, whether it came from Logiqx or
//!    ClrMamePro, No-Intro or TOSEC.
//! 2. **Streaming XML parsing.** The Logiqx parser reads XML in bounded
//!    events, never loading the full document into memory, and explicitly
//!    rejects DOCTYPE, entity declarations, and unsupported entity references.
//! 3. **Collision-aware indexes.** When two entries share a CRC32 (or any
//!    other hash), both are kept. The audit reports the collision rather than
//!    silently picking one.
//! 4. **Read-only audit.** The audit takes hashes _already known_ to
//!    EmuWiz as input; it never hashes local files. Every verdict
//!    distinguishes between exact, probable, filename-only, ambiguous, and
//!    no-evidence outcomes.
//!
//! # Security
//!
//! - DOCTYPE declarations are rejected.
//! - Entity declarations and unsupported entity references are rejected.
//! - XML depth is manually enforced.
//! - Configurable ceilings bound file size, entry count, ROM count, and
//!   identifier lengths.
//! - Every parse warning includes byte offset and source context.
//! - Unknown status values are preserved rather than discarded.

pub mod acquisition;
pub mod amiga_adf_identity;
pub mod arcade_member_hashes;
pub mod arcade_titles;
pub mod archive;
pub mod archive_mounts;
pub mod audit;
pub mod authority;
pub mod auto_catalogues;
pub mod auto_identify;
pub mod bulk_verify;
mod carried_answers;
pub mod catalogue_change;
pub mod catalogue_import;
pub mod catalogue_overview;
pub mod catalogue_recognition;
pub mod catalogue_selection;
pub mod catalogue_status;
pub mod catalogue_support;
pub mod catalogue_trial;
pub mod chd_evidence_cache;
pub mod chd_track_audit;
pub mod classification;
pub mod collection_counts;
pub mod consulted_lists;
pub mod coverage;
pub mod coverage_expectations;
pub mod custom_dat;
pub mod custom_sources;
pub mod dependency;
pub mod dim_contents;
pub mod disk_audit;
pub mod divergence;
pub mod duel;
mod entry_parts;
pub mod expected_inventory;
pub mod extras_lists;
pub mod firmware_evidence;
pub mod format_advice;
pub mod game_check;
pub mod gaming_guard;
pub mod hash;
pub mod header_match;
pub mod identity;
pub mod index;
pub mod library_identity_projection;
pub mod library_identity_summary;
pub mod library_verification;
pub mod libretro_source;
pub mod limits;
pub mod mame_arcade_join;
pub mod mame_input_metadata;
pub mod mame_merged_reconstruction;
/// Checksum-driven MAME set normalisation. Planning is read-only; applying is
/// explicit, staged, no-clobber, and journaled for undo.
pub mod mame_normalizer;
pub mod managed_sources;
pub mod model;
pub mod name_candidates;
pub mod name_preference;
/// Neo Geo MVS/AES multi-ROM set coherence: a thin, read-only projection
/// over the existing `set`/`dependency` engine plus MAME ROM-region role
/// evidence. See that module's own doc for the reuse contract.
pub mod naming_preference;
pub mod neogeo_set;
pub mod older_entries;
pub mod open_decisions;
pub mod other_version;
pub mod pack_detect;
pub mod parser;
pub mod parsers;
pub mod platform_discovery;
pub mod policy;
pub mod reaudit;
#[cfg(test)]
mod regression;
pub mod release_names;
pub mod rename_apply;
pub mod rename_plan;
pub mod rename_policy;
pub mod rom_organisation;
pub(crate) mod rule_changes;
pub mod rvz_disc;
pub mod saved_checksum;
pub mod set;
pub mod single_archive_rename;
pub mod sources;
pub mod title_choice;
pub mod title_without_read;
pub mod tosec_disk_identity;
pub mod tosec_release_pack;
pub mod tosec_system_projection;
pub mod trusted_dtd;
pub mod update_health;
pub mod updates;

pub use mame_input_metadata::{MameControlMetadata, MameInputMetadata};

pub mod configured_catalogues;
pub mod current_dat_identity;
pub mod unfinished_check;
pub mod workflow_status;
pub(crate) mod zip_kinds;
