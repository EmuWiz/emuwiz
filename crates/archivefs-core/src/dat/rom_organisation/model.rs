//! The canonical ROM organisation model.
//!
//! An organisation plan is a **read-only proposal**: for every candidate ROM
//! it names the destination under the configured master ROM root, the
//! canonical platform it belongs to, the provenance of that platform
//! assignment, and a status. Generating a plan never creates, moves, renames
//! or deletes anything; only an explicitly approved transaction may mutate.
//!
//! The four organisation modes are separate, explicit user choices and are
//! never combined implicitly:
//!
//! - [`OrganisationMode::RenameInPlace`] renames the file to its canonical
//!   name inside its current directory;
//! - [`OrganisationMode::MoveRealFile`] moves the real file into the
//!   canonical platform directory under the master ROM root;
//! - [`OrganisationMode::OrganiseSymlinkOnly`] moves only the symlink *object*
//!   (never dereferencing or touching its target);
//! - [`OrganisationMode::BuildLinkedLibrary`] leaves every regular source
//!   exactly where it is and plans a symlink at the canonical destination
//!   beneath an explicitly chosen linked-library root.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::dat::classification::{
    ContentSelectionPolicy, DatContentClassification, DatOriginalMetadata,
};

/// How a game's file should be organised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganisationMode {
    /// Rename the file in place to its canonical name (same directory).
    RenameInPlace,
    /// Move the real file into the canonical platform directory.
    MoveRealFile,
    /// Move only the symlink object into the canonical platform directory;
    /// the link target is never dereferenced or touched.
    OrganiseSymlinkOnly,
    /// Build an organised library of links: every safe regular source stays
    /// exactly where it is and the canonical organised destination becomes a
    /// symlink pointing to it (`CreateSymlink` transaction entries under an
    /// explicitly chosen linked-library root).
    BuildLinkedLibrary,
}

impl OrganisationMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::RenameInPlace => "Rename in place",
            Self::MoveRealFile => "Move real file",
            Self::OrganiseSymlinkOnly => "Advanced: reorganise existing symlinks",
            Self::BuildLinkedLibrary => "Build linked library",
        }
    }

    /// Whether this mode mutates the source object itself. Only the linked-
    /// library mode leaves every original file exactly where it is; its
    /// mutation is confined to creating links beneath the approved library
    /// root.
    pub fn leaves_sources_untouched(self) -> bool {
        matches!(self, Self::BuildLinkedLibrary)
    }
}

/// The status of one proposed organisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganisationStatus {
    /// Ready to apply after explicit approval.
    Suggested,
    /// The file already sits at its canonical destination.
    AlreadyOrganised,
    /// The destination is occupied, or two plans target the same path.
    Conflict,
    /// The file cannot be organised (unknown/conflicted platform, unsafe
    /// name, wrong object kind for the mode, ...).
    Blocked,
    /// The feature does not support this case safely (cross-filesystem move,
    /// directory source, ...).
    Unsupported,
}

impl OrganisationStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Suggested => "Suggested",
            Self::AlreadyOrganised => "Already organised",
            Self::Conflict => "Conflict",
            Self::Blocked => "Blocked",
            Self::Unsupported => "Unsupported",
        }
    }
}

/// Why a planned rename or move conflicts, as a kind (the reason's words
/// may change; this does not).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConflictKind {
    /// Two planned games would get the same name in one folder.
    SameNameInPlan,
    /// Two planned games would get names that differ only in capitals.
    CaseOnlyInPlan,
    /// A file (or another link) already has the new name.
    DestinationExists,
    /// A file whose name differs from the new one only in capitals exists.
    CaseOnlyExists,
}

/// One proposed organisation for one source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganisationPlanEntry {
    /// Object approved in preview. Legacy plans must be regenerated.
    #[serde(default)]
    pub source_identity: Option<crate::dat::rename_apply::model::ObjectIdentity>,
    /// Exact catalogue identity and path associations reviewed in this preview.
    #[serde(default)]
    pub catalogue_binding: Option<serde_json::Value>,
    /// Move mode only: the top sheet (`.cue`/`.m3u`/`.m3u8`/`.gdi`) of the
    /// disc set this file belongs to. Every file of a set moves together,
    /// names unchanged, or none of them moves (see `disc_sets`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disc_set: Option<PathBuf>,
    pub source_path: PathBuf,
    pub destination_path: PathBuf,
    /// Canonical platform id, when resolved strongly enough.
    pub platform: Option<String>,
    /// The platform's display name, for the user.
    pub platform_display_name: String,
    /// Human provenance of the platform assignment: "RomM", "Verified DAT",
    /// "Manual", "Existing game identity", ...
    pub platform_source: String,
    /// The canonical RomM-compatible platform slug, when a mapping exists.
    /// This is a *RomM-specific fact*: it is only populated by the explicit
    /// RomM-specific frontend-layout workflows (see
    /// `platform_evidence_fusion::romm_platform_mapping`) and is never
    /// required by - or consulted during - generic organisation.
    pub slug: Option<String>,
    /// The neutral EmuWiz layout folder for the platform, derived from the
    /// canonical platform registry (`platform::canonical_layout_folder`).
    /// Generic organisation destinations are `master_root/<layout_folder>/`.
    #[serde(default)]
    pub layout_folder: Option<String>,
    pub mode: OrganisationMode,
    pub content_classification: Option<DatContentClassification>,
    pub original_metadata: DatOriginalMetadata,
    pub status: OrganisationStatus,
    /// Why the entry is Blocked / Unsupported / Conflict, when it is.
    pub reason: Option<String>,
    /// For a Conflict: which kind, decided where the conflict is found, so
    /// pages group refusals by kind and never by their wording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<ConflictKind>,
    /// Evidence-first preview only (see
    /// [`super::plan::build_rename_plan_from_evidence`]): the file was not read
    /// at preview. `None`: its content was captured at preview, as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_capture: Option<DeferredCapture>,
}

/// What an evidence-first preview recorded instead of reading the file, and
/// what Apply requires before renaming it: the exact metadata seen at
/// preview, and the SHA-1 that the file's current saved catalogue check
/// recorded for the file itself. That is always the raw file's own hash (for
/// a zip, the outer archive; for a headered ROM, the whole file), never the
/// matched archive member or header-stripped hash, so like is compared with
/// like.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredCapture {
    pub snapshot: crate::dat::rename_apply::identity::PreviewSnapshot,
    /// Lower-case hex. `None` (Rename Games): no hash is compared; the exact
    /// metadata alone, on storage where every change to a file shows in it,
    /// says Apply reads the file the person was shown.
    pub expected_raw_sha1: Option<String>,
    /// A 7z or RAR whose evidence was asked for. Never written down or read
    /// back: a plan from anywhere else has to be proved again.
    #[serde(skip)]
    pub single_archive: Option<crate::dat::single_archive_rename::SingleArchive>,
}

impl OrganisationPlanEntry {
    /// Whether this is a 7z or RAR that may get another file name: by what
    /// the library knows, or (`confirmed`) by the look at Apply. Never on a
    /// system that finds its games by their file names.
    pub(crate) fn is_single_archive(&self, confirmed: bool) -> bool {
        use crate::dat::single_archive_rename::{SingleArchive, may_ask};
        let mark = self
            .deferred_capture
            .as_ref()
            .and_then(|deferred| deferred.single_archive);
        let marked = match mark {
            Some(SingleArchive::Confirmed) => true,
            Some(SingleArchive::Shown) => !confirmed,
            None => false,
        };
        marked
            && may_ask(&self.source_path)
            && !crate::dat::rename_policy::system_keeps_file_names(self.platform.as_deref())
    }
}

/// A read-only organisation plan over one batch of candidates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganisationPlan {
    /// The configured canonical ROM root (never hard-coded).
    pub master_root: PathBuf,
    pub mode: OrganisationMode,
    pub content_policy: ContentSelectionPolicy,
    pub classifier_version: String,
    /// Bumped whenever the plan is (re)built; apply rejects a stale plan.
    pub generation: u64,
    pub entries: Vec<OrganisationPlanEntry>,
}

impl OrganisationPlan {
    /// The entries that are Suggested and therefore eligible to apply.
    pub fn suggested(&self) -> impl Iterator<Item = &OrganisationPlanEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.status == OrganisationStatus::Suggested)
    }
}
