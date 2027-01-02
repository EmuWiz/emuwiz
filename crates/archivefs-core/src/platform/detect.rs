//! Evidence-based platform detection.
//!
//! Detection answers three questions, not one: *which* platform, *how sure*,
//! and *on what evidence*. A caller that only wants the first can use
//! [`PlatformDetectionReport::platform`], but the confidence and the evidence
//! are always computed, because a confident-looking wrong answer is worse than
//! an honest "unknown".
//!
//! # Priority
//!
//! Evidence is ranked by [`DetectionSource`], strongest first:
//!
//! 1. An explicit user assignment.
//! 2. Existing trusted platform metadata.
//! 3. An exact normalised folder alias.
//! 4. A bounded file signature.
//! 5. A distinctive multi-file layout.
//! 6. Emulator or profile context.
//! 7. A strong, platform-specific extension.
//! 8. A weak, shared extension.
//!
//! A weaker source never overrides a stronger contradictory one. That single
//! rule is what fixes the ScummVM `RESOURCE.GEN` misclassification: an
//! extension (rank 8) cannot displace the folder that contains it (rank 3).
//!
//! # Read-only and bounded
//!
//! The only filesystem access is `symlink_metadata`, one `read_dir` of the
//! containing directory when layout evidence is requested, and at most
//! [`MAX_MAGIC_READ_BYTES`](super::MAX_MAGIC_READ_BYTES) bytes per magic rule.
//! Reviewed structural tape/disk observers have their own explicit budgets;
//! Oric TAP validates a complete input up to 8 MiB through shared safe reads.
//! Nothing is written or extracted; no process or network request is made.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{
    LayoutRule, MAX_MAGIC_READ_BYTES, PLATFORMS, Platform, extension_of, is_shared_extension,
    normalize_alias, platform_by_id, platform_for_alias,
};
use crate::safe_read::TrustedRoots;

/// How sure detection is. Deliberately four states: "we do not know" and "we
/// cannot choose between these" are different answers and a person needs to
/// see which one they have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectionConfidence {
    /// Nothing usable was found. A valid result, not a failure.
    Unknown,
    /// Several platforms fit the evidence equally well and none of them wins.
    /// No platform is selected.
    Ambiguous,
    /// One platform fits best, but the evidence could be wrong.
    Probable,
    /// The evidence is decisive: an explicit assignment, or a signature.
    Confirmed,
}

impl DetectionConfidence {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Ambiguous => "Ambiguous",
            Self::Probable => "Probable",
            Self::Confirmed => "Confirmed",
        }
    }

    /// Whether a person should be asked before this result is relied on.
    pub fn requires_confirmation(self) -> bool {
        matches!(self, Self::Ambiguous | Self::Unknown | Self::Probable)
    }
}

/// Where one piece of evidence came from. The ordering *is* the priority: a
/// larger value outranks a smaller one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectionSource {
    /// A shared extension: `.bin`, `.iso`, `.zip` and friends.
    SharedExtension,
    /// An extension specific enough to mean something on its own.
    StrongExtension,
    /// The emulator or core the surrounding context implies.
    EmulatorContext,
    /// A distinctive arrangement of files in the containing directory.
    Layout,
    /// A bounded magic-byte match at a known offset.
    Signature,
    /// An exact whole-component folder alias.
    FolderAlias,
    /// Platform metadata already recorded and trusted.
    TrustedMetadata,
    /// A person said so.
    ExplicitAssignment,
}

impl DetectionSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::SharedExtension => "shared file extension",
            Self::StrongExtension => "platform-specific file extension",
            Self::EmulatorContext => "emulator context",
            Self::Layout => "file layout",
            Self::Signature => "file signature",
            Self::FolderAlias => "folder name",
            Self::TrustedMetadata => "existing platform metadata",
            Self::ExplicitAssignment => "manual assignment",
        }
    }

    /// Whether evidence from this source can, by itself, confirm a platform.
    fn is_decisive(self) -> bool {
        matches!(self, Self::ExplicitAssignment | Self::Signature)
    }
}

/// One observed fact and what it points at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DetectionEvidence {
    pub source: DetectionSource,
    /// The canonical platform this fact points at.
    pub platform: &'static str,
    /// What was actually observed, in a person's words.
    pub detail: String,
    /// Whether this fact settles the platform on its own.
    ///
    /// Usually implied by [`DetectionSource::is_decisive`], but not always:
    /// structural evidence can be strong without being conclusive. An Atari ST
    /// `.st` image is recognised from a valid FAT12 boot sector, which a PC DOS
    /// floppy of the same geometry also has - real evidence, but not proof - so
    /// that fact arrives here with `conclusive: false` while a Pasti `.stx`
    /// container, a format written only for Atari ST media, arrives with `true`.
    pub conclusive: bool,
}

/// A platform the evidence allows, with the best evidence for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlatformCandidate {
    pub platform: &'static str,
    pub display_name: &'static str,
    pub best_source: DetectionSource,
}

/// What to detect, and what is already known about it.
///
/// Built with [`DetectionRequest::new`] and then narrowed: a caller supplies
/// only what it actually has, and anything it does not know stays `None`
/// rather than being guessed.
#[derive(Debug, Clone)]
pub struct DetectionRequest<'a> {
    pub path: &'a Path,
    /// The configured source folder the path was found under. Folder-alias
    /// matching never looks above it.
    pub source_root: &'a Path,
    /// A platform a person explicitly assigned. Outranks everything.
    pub manual_platform: Option<&'a str>,
    /// A platform already recorded and trusted - for example inherited from
    /// the parent game directory during a scan.
    pub trusted_platform: Option<&'a str>,
    /// Emulator or core context, when the surrounding workflow knows it.
    pub emulator_context: Option<&'a str>,
    /// Whether the containing directory may be listed for layout evidence.
    /// One bounded `read_dir`, off by default so a caller opts in.
    pub inspect_layout: bool,
    /// Whether bounded signature reads are allowed. Off by default for the
    /// same reason.
    pub read_signatures: bool,
    /// The configured source roots a symlink may resolve into.
    ///
    /// Empty by default, which refuses every symlink - see
    /// [`crate::safe_read`]. A library whose game files are symlinks into a
    /// download tree needs both roots supplied before a signature can be read
    /// through one.
    pub trusted_roots: TrustedRoots,
}

impl<'a> DetectionRequest<'a> {
    pub fn new(path: &'a Path, source_root: &'a Path) -> Self {
        Self {
            path,
            source_root,
            manual_platform: None,
            trusted_platform: None,
            emulator_context: None,
            inspect_layout: false,
            read_signatures: false,
            trusted_roots: TrustedRoots::none(),
        }
    }

    /// Permits signature reads through a symlink whose link and canonical
    /// target both lie inside one of these configured source roots. Governs
    /// reading only; nothing here is ever a write destination.
    pub fn with_trusted_roots(mut self, roots: TrustedRoots) -> Self {
        self.trusted_roots = roots;
        self
    }

    pub fn with_manual_platform(mut self, platform: Option<&'a str>) -> Self {
        self.manual_platform = platform;
        self
    }

    pub fn with_trusted_platform(mut self, platform: Option<&'a str>) -> Self {
        self.trusted_platform = platform;
        self
    }

    pub fn with_emulator_context(mut self, emulator: Option<&'a str>) -> Self {
        self.emulator_context = emulator;
        self
    }

    /// Enables a bounded directory listing, fixed signatures and reviewed
    /// structural observers, each with its own explicit read budget.
    pub fn inspecting_content(mut self) -> Self {
        self.inspect_layout = true;
        self.read_signatures = true;
        self
    }
}

/// The full result: what was chosen, how sure, on what evidence, and what else
/// it could have been.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlatformDetectionReport {
    /// The selected canonical platform, or `None` for Ambiguous and Unknown.
    pub platform: Option<&'static str>,
    pub display_name: Option<&'static str>,
    pub confidence: DetectionConfidence,
    /// The source that decided the outcome, if one did.
    pub deciding_source: Option<DetectionSource>,
    /// Every fact gathered, strongest first. Deterministic.
    pub evidence: Vec<DetectionEvidence>,
    /// Platforms the evidence also allows, sorted by identifier.
    pub candidates: Vec<PlatformCandidate>,
    /// Why no single platform could be chosen, when none could.
    pub ambiguity_reason: Option<String>,
    pub requires_confirmation: bool,
    /// Reads the detector attempted that did not complete: an I/O error, a
    /// read that stopped short of a range the file's own length promised,
    /// or a file that changed under inspection. Empty means every read the
    /// detector tried completed, so a "no platform" verdict is the bytes'
    /// own answer; non-empty means the verdict is incomplete and a caller
    /// must not treat it as proof that nothing is there.
    #[serde(default)]
    pub inspection_problems: Vec<String>,
    /// True when the selected platform came from an explicit assignment, so
    /// the GUI can say "Manually assigned" rather than "Detected".
    pub manually_assigned: bool,
}

impl PlatformDetectionReport {
    fn unknown(evidence: Vec<DetectionEvidence>, reason: Option<String>) -> Self {
        Self {
            platform: None,
            display_name: None,
            confidence: DetectionConfidence::Unknown,
            deciding_source: None,
            evidence,
            candidates: Vec::new(),
            ambiguity_reason: reason,
            requires_confirmation: true,
            manually_assigned: false,
            inspection_problems: Vec::new(),
        }
    }

    /// A one-line summary for a list view.
    pub fn summary(&self) -> String {
        match (self.platform, self.confidence) {
            (Some(platform), confidence) => format!(
                "{} ({}, from {})",
                super::display_name_for(platform),
                confidence.label().to_lowercase(),
                self.deciding_source
                    .map(DetectionSource::label)
                    .unwrap_or("no evidence")
            ),
            (None, DetectionConfidence::Ambiguous) => format!(
                "Ambiguous between {}",
                self.candidates
                    .iter()
                    .map(|candidate| candidate.display_name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            (None, _) => "Platform unknown".to_string(),
        }
    }
}

/// Detects the platform for one path.
///
/// Read-only and bounded - see the module documentation for exactly which
/// filesystem calls are made.
pub fn detect_platform_report(request: &DetectionRequest<'_>) -> PlatformDetectionReport {
    let mut evidence: Vec<DetectionEvidence> = Vec::new();

    // 1. An explicit assignment ends the question. Nothing below may contradict
    //    it, and it is never re-derived.
    if let Some(manual) = request.manual_platform.and_then(canonical_id) {
        evidence.push(DetectionEvidence {
            source: DetectionSource::ExplicitAssignment,
            conclusive: DetectionSource::ExplicitAssignment.is_decisive(),
            platform: manual,
            detail: "a platform was assigned explicitly for this entry".to_string(),
        });
        return PlatformDetectionReport {
            platform: Some(manual),
            display_name: Some(super::display_name_for(manual)),
            confidence: DetectionConfidence::Confirmed,
            deciding_source: Some(DetectionSource::ExplicitAssignment),
            evidence,
            candidates: Vec::new(),
            ambiguity_reason: None,
            requires_confirmation: false,
            manually_assigned: true,
            inspection_problems: Vec::new(),
        };
    }

    // 2. Trusted metadata - including a platform inherited from the containing
    //    game directory during a scan.
    if let Some(trusted) = request.trusted_platform.and_then(canonical_id) {
        evidence.push(DetectionEvidence {
            source: DetectionSource::TrustedMetadata,
            conclusive: DetectionSource::TrustedMetadata.is_decisive(),
            platform: trusted,
            detail: "this entry already carries trusted platform metadata".to_string(),
        });
    }

    // 3. Folder aliases, nearest containing folder first.
    let mut folder_platform: Option<&'static str> = None;
    if let Some((platform, folder)) = folder_alias_evidence(request.path, request.source_root) {
        folder_platform = Some(platform.id);
        evidence.push(DetectionEvidence {
            source: DetectionSource::FolderAlias,
            conclusive: DetectionSource::FolderAlias.is_decisive(),
            platform: platform.id,
            detail: format!("the containing folder `{folder}` names this platform exactly"),
        });
    }

    // 4. Bounded signature reads: fixed-offset magic first, then the shared
    //    structural formats, which recognise a container by the consistency of
    //    its header fields rather than by a constant.
    let mut problems: Vec<String> = Vec::new();
    if request.read_signatures {
        evidence.extend(signature_evidence(
            request.path,
            &request.trusted_roots,
            &mut problems,
        ));
        evidence.extend(structural_format_evidence(
            request.path,
            &request.trusted_roots,
            folder_platform,
            &mut problems,
        ));
    }

    // 5. Layout evidence from the containing directory.
    if request.inspect_layout {
        evidence.extend(layout_evidence(request.path, &request.trusted_roots));
    }

    // 6. Emulator context.
    if let Some(emulator) = request.emulator_context {
        for platform in PLATFORMS
            .iter()
            .filter(|platform| platform.preferred_emulator == Some(emulator))
        {
            evidence.push(DetectionEvidence {
                source: DetectionSource::EmulatorContext,
                conclusive: DetectionSource::EmulatorContext.is_decisive(),
                platform: platform.id,
                detail: format!("the surrounding workflow is using {emulator}"),
            });
        }
    }

    // 7 and 8. Extensions, ranked.
    let extension = extension_of(request.path);
    if let Some(extension) = &extension {
        for platform in PLATFORMS {
            if platform.has_strong_extension(extension) && !is_shared_extension(extension) {
                evidence.push(DetectionEvidence {
                    source: DetectionSource::StrongExtension,
                    conclusive: DetectionSource::StrongExtension.is_decisive(),
                    platform: platform.id,
                    detail: format!("`.{extension}` is specific to this platform"),
                });
            }
        }
        for platform in PLATFORMS {
            if platform.has_weak_extension(extension) {
                evidence.push(DetectionEvidence {
                    source: DetectionSource::SharedExtension,
                    conclusive: DetectionSource::SharedExtension.is_decisive(),
                    platform: platform.id,
                    detail: format!(
                        "`.{extension}` is shared with other platforms, so it only narrows the result"
                    ),
                });
            }
        }
    }

    // A folder that names a system EmuWiz knows by its folder name alone (no
    // emulator route) never outranks what the file itself shows for a
    // playable system (owner, 31 Dec 2026): a `.fds` under `fds/` stays NES.
    // The one exception the owner allowed: a file with an ending that belongs
    // to that system alone (an `.sg` under `sg1000`); never `.bin`, `.md`, an
    // archive or any ending a playable system also uses.
    let listed_here = |folder: &str| {
        extension.as_deref().is_some_and(|ending| {
            crate::package_listing::is_own_ending(folder, &ending.to_ascii_lowercase())
        })
    };
    if let Some(folder) =
        folder_platform.filter(|id| crate::package_listing::is_name_only(id) && !listed_here(id))
    {
        let file_shows_playable = evidence.iter().any(|item| {
            matches!(
                item.source,
                DetectionSource::Signature
                    | DetectionSource::Layout
                    | DetectionSource::StrongExtension
                    | DetectionSource::EmulatorContext
            ) && !crate::package_listing::is_name_only(item.platform)
        });
        if file_shows_playable {
            evidence.retain(|item| {
                !(item.source == DetectionSource::FolderAlias && item.platform == folder)
            });
        }
    }

    // Deterministic order: strongest source first, then by platform id, then
    // by detail - so the same inputs always produce the same report whatever
    // order the filesystem listed anything in.
    evidence.sort_by(|left, right| {
        right
            .source
            .cmp(&left.source)
            .then_with(|| left.platform.cmp(right.platform))
            .then_with(|| left.detail.cmp(&right.detail))
    });

    let mut report = decide(evidence, extension.as_deref());
    report.inspection_problems = problems;
    report
}

/// Chooses an outcome from gathered evidence. Pure: no I/O.
fn decide(evidence: Vec<DetectionEvidence>, extension: Option<&str>) -> PlatformDetectionReport {
    let Some(strongest) = evidence.first().map(|item| item.source) else {
        return PlatformDetectionReport::unknown(
            evidence,
            Some("no folder, signature, layout or extension evidence was found".to_string()),
        );
    };

    // Only the strongest tier decides. Weaker contradictory evidence is
    // retained for display but never competes - that is the whole point.
    // Within the signature tier, decisive evidence (a `Strong` magic rule or
    // a validated structure) outranks corroborating evidence (a shared
    // signature): a disc whose SYSTEM.CNF boots a PlayStation 2 executable
    // is a PS2 disc even though `PLAYSTATION` names the PS1 as well, and a
    // `SEGA 32X` cartridge header settles 32X over the shared `SEGA` bytes.
    let leaders: Vec<&'static str> = {
        let at_tier: Vec<&DetectionEvidence> = evidence
            .iter()
            .filter(|item| item.source == strongest)
            .collect();
        let decisive_only =
            strongest == DetectionSource::Signature && at_tier.iter().any(|item| item.conclusive);
        let mut ids: Vec<&'static str> = at_tier
            .iter()
            .filter(|item| !decisive_only || item.conclusive)
            .map(|item| item.platform)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    };

    let candidates = candidates_from(&evidence);

    // Several platforms tie at the strongest tier. If they are all the same
    // hardware under different stored identifiers - `PC Engine` and
    // `TurboGrafx-16`, `PC-98` and `NEC PC-9801` - that is not a real
    // ambiguity, so the first identifier in sorted order is chosen
    // deterministically and the equivalence is recorded as evidence. Anything
    // else is genuinely ambiguous and is reported as such rather than guessed.
    let leaders = if leaders.len() > 1 && all_mutually_equivalent(&leaders) {
        vec![leaders[0]]
    } else {
        leaders
    };

    // Several platforms tie at the strongest tier: say so rather than pick.
    if leaders.len() > 1 {
        return PlatformDetectionReport {
            platform: None,
            display_name: None,
            confidence: DetectionConfidence::Ambiguous,
            deciding_source: Some(strongest),
            ambiguity_reason: Some(format!(
                "{} platforms share the strongest available evidence ({}): {}",
                leaders.len(),
                strongest.label(),
                leaders.join(", ")
            )),
            evidence,
            candidates,
            requires_confirmation: true,
            manually_assigned: false,
            inspection_problems: Vec::new(),
        };
    }

    let selected = leaders[0];

    // A shared extension on its own is never an answer.
    if strongest == DetectionSource::SharedExtension {
        let shared = extension.unwrap_or("shared");
        return PlatformDetectionReport {
            platform: None,
            display_name: None,
            confidence: if candidates.len() > 1 {
                DetectionConfidence::Ambiguous
            } else {
                DetectionConfidence::Unknown
            },
            deciding_source: Some(strongest),
            ambiguity_reason: Some(format!(
                "the only evidence is the shared `.{shared}` extension, which several platforms use"
            )),
            evidence,
            candidates,
            requires_confirmation: true,
            manually_assigned: false,
            inspection_problems: Vec::new(),
        };
    }

    // The priority order exists to settle *conflicts*: when a folder name and a
    // signature disagree, the folder wins. When they agree, that is
    // corroboration, and reporting it as merely Probable would understate what
    // is actually known. So the selected platform is Confirmed whenever some
    // fact that settles it also points at it, whatever tier was strongest.
    //
    // `conclusive` rather than `source.is_decisive()` is what keeps that honest
    // for structural formats. A valid Atari ST `.st` boot sector is Signature-tier
    // evidence, but a PC DOS floppy of the same geometry has the same structure,
    // so it arrives non-conclusive: on its own it reaches Probable, and only a
    // folder alias naming the same platform raises it to Confirmed. A Pasti
    // `.stx` container, which exists only for Atari ST media, is conclusive and
    // needs no corroboration.
    let conclusive_for_selected = evidence
        .iter()
        .any(|item| item.conclusive && item.platform == selected);
    // Strong-but-not-conclusive structure, corroborated by the folder naming the
    // same platform: two independent kinds of evidence agreeing.
    let structure_and_folder_agree = evidence.iter().any(|item| {
        item.source == DetectionSource::Signature && !item.conclusive && item.platform == selected
    }) && evidence
        .iter()
        .any(|item| item.source == DetectionSource::FolderAlias && item.platform == selected);
    // A shared signature that happens to fit the folder does not confirm it
    // when decisive evidence names a different machine: a `SEGA 32X`
    // cartridge in a `megadrive` folder is still the folder's call, but only
    // as Probable, with the 32X candidate on show.
    let decisive_contradiction = evidence.iter().any(|item| {
        item.source == DetectionSource::Signature && item.conclusive && item.platform != selected
    });
    let confidence =
        if conclusive_for_selected || (structure_and_folder_agree && !decisive_contradiction) {
            DetectionConfidence::Confirmed
        } else {
            DetectionConfidence::Probable
        };
    PlatformDetectionReport {
        platform: Some(selected),
        display_name: Some(super::display_name_for(selected)),
        confidence,
        deciding_source: Some(strongest),
        ambiguity_reason: None,
        evidence,
        candidates,
        requires_confirmation: confidence.requires_confirmation(),
        manually_assigned: false,
        inspection_problems: Vec::new(),
    }
}

/// Whether every identifier in `ids` is declared equivalent to every other -
/// the same machine stored under more than one name.
fn all_mutually_equivalent(ids: &[&'static str]) -> bool {
    ids.iter().all(|left| {
        let equivalents = super::equivalent_platform_ids(left);
        ids.iter()
            .all(|right| right == left || equivalents.contains(right))
    })
}

/// Every platform any evidence pointed at, with its best source. Sorted by
/// identifier so the list is stable.
fn candidates_from(evidence: &[DetectionEvidence]) -> Vec<PlatformCandidate> {
    let mut candidates: Vec<PlatformCandidate> = Vec::new();
    for item in evidence {
        match candidates
            .iter_mut()
            .find(|candidate| candidate.platform == item.platform)
        {
            Some(existing) => {
                if item.source > existing.best_source {
                    existing.best_source = item.source;
                }
            }
            None => candidates.push(PlatformCandidate {
                platform: item.platform,
                display_name: super::display_name_for(item.platform),
                best_source: item.source,
            }),
        }
    }
    candidates.sort_by(|left, right| left.platform.cmp(right.platform));
    candidates
}

/// The canonical identifier for a hint, if this build knows it. An unknown
/// stored identifier is deliberately *not* dropped: it is returned as-is only
/// when it exactly matches a registry id, so a typo can never become a
/// platform.
fn canonical_id(hint: &str) -> Option<&'static str> {
    platform_by_id(hint)
        .map(|platform| platform.id)
        .or_else(|| platform_for_alias(hint).map(|platform| platform.id))
}

/// Walks directory components from the file's own folder upward to, and
/// including, `source_root`. The file's own name is never treated as a folder.
/// Nearest folder wins, except as [`nearest_platform_folder`] explains.
fn folder_alias_evidence(path: &Path, source_root: &Path) -> Option<(&'static Platform, String)> {
    let relative = path.strip_prefix(source_root).ok()?;
    let mut components: Vec<_> = relative.components().collect();
    components.pop();
    let mut folders: Vec<String> = components
        .iter()
        .rev()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    if let Some(root) = source_root.file_name() {
        folders.push(root.to_string_lossy().into_owned());
    }
    nearest_platform_folder(&folders)
}

/// The platform folder among `folders` (nearest first). The nearest match
/// wins, except that a folder matching only once a parenthesised suffix is
/// removed - the No-Intro/TOSEC title convention, as in
/// `pc-8800-series/Enterprise (MIA)/` - never outranks an enclosing folder
/// that names a platform. Real library 2026-11-12: a PC-8801 game was filed as
/// the Enterprise 64/128 computer by its title folder. Only which folder is
/// read changes; the result is still folder evidence, never a verified fact.
pub fn nearest_platform_folder(folders: &[String]) -> Option<(&'static Platform, String)> {
    let index = folders
        .iter()
        .position(|name| folder_alias_with_suffixes(name).is_some())?;
    let name = &folders[index];
    let platform = folder_alias_with_suffixes(name)?;
    let title_like = platform_for_alias(name).is_none() && name.trim_end().ends_with(')');
    if title_like
        && let Some((outer, outer_name)) = folders[index + 1..]
            .iter()
            .find_map(|outer| folder_alias_with_suffixes(outer).map(|p| (p, outer)))
    {
        return Some((outer, outer_name.clone()));
    }
    Some((platform, name.clone()))
}

/// An exact alias match, also tolerating the two suffix conventions real
/// collection folders use: a parenthesised suffix and a trailing date.
/// Matching stays exact after the suffix is removed - never a substring.
fn folder_alias_with_suffixes(segment: &str) -> Option<&'static Platform> {
    if let Some(platform) = platform_for_alias(segment) {
        return Some(platform);
    }
    if let Some((base, _)) = segment.split_once('(')
        && let Some(platform) = platform_for_alias(base.trim_end())
    {
        return Some(platform);
    }
    let bytes = segment.as_bytes();
    let date_start = (0..bytes.len().saturating_sub(9)).find(|&index| {
        bytes[index..]
            .get(0..4)
            .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
            && bytes.get(index + 4) == Some(&b'-')
            && bytes[index + 5..]
                .get(0..2)
                .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
            && bytes.get(index + 7) == Some(&b'-')
            && bytes[index + 8..]
                .get(0..2)
                .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
    })?;
    platform_for_alias(segment[..date_start].trim_end_matches([' ', '-', '_']))
}

/// Bounded signature checks. One short read per distinct offset, never more
/// than [`MAX_MAGIC_READ_BYTES`] bytes, and only on a real file that is not a
/// symlink.
fn signature_evidence(
    path: &Path,
    trusted: &TrustedRoots,
    problems: &mut Vec<String>,
) -> Vec<DetectionEvidence> {
    // One validated handle for every rule, rather than reopening per rule:
    // fewer syscalls, and the file cannot change identity between rules.
    let mut file = match crate::safe_read::open_bounded_read(path, trusted) {
        Ok(file) => file,
        // A host I/O failure is an incomplete inspection and is recorded;
        // every policy refusal - a directory, a device, a broken or looping
        // symlink, a target outside the configured roots - simply yields no
        // signature evidence. Detection then falls back to folder and
        // extension evidence and says honestly that it is only Probable.
        Err(refusal) => {
            if let Some(detail) = host_failure(&refusal) {
                problems.push(format!("signature read: {detail}"));
            }
            return Vec::new();
        }
    };
    let file_len = file.len();
    let through_symlink = file.resolved_via_symlink();

    let mut evidence = Vec::new();
    for platform in PLATFORMS {
        for rule in platform.magic {
            debug_assert!(
                rule.bytes.len() <= MAX_MAGIC_READ_BYTES,
                "a signature rule must stay within the documented read bound"
            );
            let in_range = rule.offset.saturating_add(rule.bytes.len() as u64) <= file_len;
            let actual = file.read_exact_at(rule.offset, rule.bytes.len(), MAX_MAGIC_READ_BYTES);
            if in_range && actual.is_none() {
                problems.push(format!(
                    "signature read at {:#x} stopped short or failed",
                    rule.offset
                ));
                continue;
            }
            if actual.is_some_and(|actual| actual == rule.bytes) {
                let mut detail = rule.description.to_string();
                if through_symlink {
                    // States that a link was followed, without naming where it
                    // pointed: the target path is not the user's concern here
                    // and does not belong in ordinary output.
                    detail.push_str(" (signature read from validated symlink target)");
                }
                evidence.push(DetectionEvidence {
                    source: DetectionSource::Signature,
                    // Only a signature reviewed as `Strong` settles a platform
                    // on its own; a `Corroborated` one (shared `SEGA`,
                    // `PLAYSTATION`, `TMR SEGA`, `ZXTape!` bytes) is real
                    // evidence that may only narrow or corroborate.
                    conclusive: rule.confidence == super::MagicConfidence::Strong,
                    platform: platform.id,
                    detail,
                });
            }
        }
    }
    evidence
}

/// Bounded structural checks for formats whose bytes identify a platform but
/// which no [`MagicRule`] can express: an AmigaDOS floppy whose root block
/// validates, a Sinclair snapshot that parses, a Super Magic Drive dump whose
/// de-interleaved header is a Mega Drive cartridge. Each is reached only for
/// its own extension, is admitted through the shared read-only policy
/// (`safe_read::open_bounded_read`, the same refusal set as a magic read, or
/// stricter: the Sinclair inspector refuses every symlink), then reads a
/// fixed, small prefix or runs the parser's own bounded read,
/// and says what it proved. A file that fails its check contributes nothing:
/// detection then falls back to folder and extension evidence exactly as
/// before.
///
/// Game Boy / Game Boy Color cartridges are deliberately not here: the scan's
/// own bounded header rule (`detect_game_boy_header_platform`) owns them, with
/// its extension/colour-flag contract and `header_identity` provenance.
///
/// These are the formats the platform × format coverage suite found were
/// accepted by their inspectors yet stored with no platform.
fn format_specific_evidence(
    path: &Path,
    trusted: &TrustedRoots,
    problems: &mut Vec<String>,
) -> Vec<DetectionEvidence> {
    let extension = extension_of(path).unwrap_or_default();
    match extension.as_str() {
        // Shared-signature families: the registry's corroborated magic
        // (`SEGA` at 0x100, `PLAYSTATION` in the volume descriptor,
        // `TMR SEGA`) names a family; these bounded checks name the machine.
        "iso" | "img" => optical_boot_evidence(path, trusted, problems),
        "bin" => {
            let optical = optical_boot_evidence(path, trusted, problems);
            if !optical.is_empty() {
                return optical;
            }
            let cartridge = mega_drive_family_evidence(path, trusted, problems);
            if !cartridge.is_empty() {
                return cartridge;
            }
            tmr_sega_evidence(path, trusted, problems)
        }
        "md" | "gen" | "68k" | "32x" => mega_drive_family_evidence(path, trusted, problems),
        "sms" | "gg" => tmr_sega_evidence(path, trusted, problems),
        "adf" => {
            let inspection = match crate::amiga_disk::inspect_amiga_floppy_in_roots(path, trusted) {
                Ok(inspection) => inspection,
                Err(crate::amiga_disk::AmigaFloppyError::Container(
                    crate::amiga_disk::DiskError::Io(error),
                )) => {
                    problems.push(format!("Amiga floppy read: {error}"));
                    return Vec::new();
                }
                Err(_) => return Vec::new(),
            };
            vec![DetectionEvidence {
                source: DetectionSource::Signature,
                conclusive: inspection.filesystem().is_some(),
                platform: "Amiga",
                detail: inspection.description(),
            }]
        }
        "z80" | "sna" | "szx" => {
            let inspection = match crate::zx_spectrum_snapshot::inspect_spectrum_snapshot_file(path)
            {
                Ok(inspection) => inspection,
                Err(crate::zx_spectrum_snapshot::SnapshotRefusal::NotReadable(detail)) => {
                    problems.push(format!("Sinclair snapshot read: {detail}"));
                    return Vec::new();
                }
                Err(_) => return Vec::new(),
            };
            vec![DetectionEvidence {
                source: DetectionSource::Signature,
                conclusive: true,
                platform: crate::zx_spectrum_snapshot::SpectrumMachine::PLATFORM,
                detail: format!(
                    "Sinclair snapshot structure validates as {}",
                    inspection.facts.format.label()
                ),
            }]
        }
        "smd" => {
            const ONE_BLOCK: usize =
                crate::smd_normalization::SMD_HEADER_LEN + crate::smd_normalization::SMD_BLOCK_LEN;
            let Some(bytes) = read_prefix(path, trusted, ONE_BLOCK, problems) else {
                return Vec::new();
            };
            if bytes.len() != ONE_BLOCK {
                return Vec::new();
            }
            let Ok(normalized) = crate::smd_normalization::normalize_smd_to_bin(&bytes) else {
                return Vec::new();
            };
            let Some(fact) =
                crate::megadrive_header_evidence::parse_megadrive_header(&normalized.bytes)
            else {
                return Vec::new();
            };
            let Some(platform) =
                crate::megadrive_header_evidence::console_name_platform(&fact.console_name)
            else {
                return Vec::new();
            };
            vec![DetectionEvidence {
                source: DetectionSource::Signature,
                conclusive: true,
                platform,
                detail: format!(
                    "Super Magic Drive dump de-interleaves to a `{}` cartridge header",
                    fact.console_name.trim()
                ),
            }]
        }
        _ => Vec::new(),
    }
}

/// Mega Drive versus 32X from the cartridge header's console name. The
/// registry's `SEGA`-at-0x100 rule is shared by both machines; the full
/// name (`SEGA MEGA DRIVE` / `SEGA GENESIS` versus `SEGA 32X`) settles it.
/// Reads the first 0x200 bytes only.
fn mega_drive_family_evidence(
    path: &Path,
    trusted: &TrustedRoots,
    problems: &mut Vec<String>,
) -> Vec<DetectionEvidence> {
    let Some(bytes) = read_prefix(
        path,
        trusted,
        crate::megadrive_header_evidence::MEGADRIVE_HEADER_PEEK_BYTES,
        problems,
    ) else {
        return Vec::new();
    };
    let Some(fact) = crate::megadrive_header_evidence::parse_megadrive_header(&bytes) else {
        return Vec::new();
    };
    let name = fact.console_name.trim();
    // Only the documented names decide; any other `SEGA…` name leaves the
    // shared signature to say "Mega Drive family" without confirming it.
    let Some(platform) = crate::megadrive_header_evidence::console_name_platform(name) else {
        return Vec::new();
    };
    // Some 32X cartridges say `SEGA GENESIS` in their header. When the
    // file's own 32X extension contradicts the name, neither fact outranks
    // the other: abstain, so the file asks instead of being confirmed as a
    // Mega Drive. A `.bin`/`.md` with that header remains a documented limit.
    if extension_of(path).as_deref() == Some("32x") && platform == "MegaDrive" {
        return Vec::new();
    }
    vec![DetectionEvidence {
        source: DetectionSource::Signature,
        conclusive: true,
        platform,
        detail: format!("cartridge header console name `{name}` at 0x100"),
    }]
}

/// Master System versus Game Gear from the `TMR SEGA` header's region
/// nibble; the signature itself is shared by both. An unrecognised nibble
/// contributes nothing, leaving the shared signatures to say what they can
/// (both machines at 0x7FF0; Master System alone at the two smaller
/// offsets, where only it has a rule); so does a nibble that contradicts
/// the file's own platform-specific extension (a Game Gear cartridge that
/// runs in Master System mode carries a Master System region code), because
/// then neither fact outranks the other. Reads at most the first 32 KiB
/// (the three documented header offsets).
fn tmr_sega_evidence(
    path: &Path,
    trusted: &TrustedRoots,
    problems: &mut Vec<String>,
) -> Vec<DetectionEvidence> {
    use crate::sms_gg_header_evidence::{SmsGgSystem, find_tmr_sega_header, parse_tmr_sega_header};
    let extension = extension_of(path).unwrap_or_default();
    let Some(bytes) = read_prefix(path, trusted, 0x8000, problems) else {
        return Vec::new();
    };
    let Some(offset) = find_tmr_sega_header(&bytes) else {
        return Vec::new();
    };
    let Some(fact) = parse_tmr_sega_header(&bytes, offset) else {
        return Vec::new();
    };
    let platform = match fact.system {
        SmsGgSystem::SmsJapan | SmsGgSystem::SmsExport => "MasterSystem",
        SmsGgSystem::GgJapan | SmsGgSystem::GgExport | SmsGgSystem::GgInternational => "GameGear",
        SmsGgSystem::Unknown(_) => return Vec::new(),
    };
    let contradicts_extension = matches!(
        (extension.as_str(), platform),
        ("gg", "MasterSystem") | ("sms", "GameGear")
    );
    if contradicts_extension {
        return Vec::new();
    }
    vec![DetectionEvidence {
        source: DetectionSource::Signature,
        conclusive: true,
        platform,
        detail: format!(
            "`TMR SEGA` header at {:#x} declares {}",
            fact.header_offset,
            fact.system.label()
        ),
    }]
}

/// Largest SYSTEM.CNF this check reads.
const MAX_SYSTEM_CNF_PREFIX: usize = 64 * 1024;

/// Optical boot evidence that names one machine where the registry's
/// corroborated `PLAYSTATION` / `SEGADISCSYSTEM` bytes name a family: a
/// `SEGADISCSYSTEM` boot sector is a Sega CD; an ISO9660 volume whose
/// SYSTEM.CNF boots with `BOOT2=` is a PlayStation 2 and with `BOOT=` a
/// PlayStation. Cooked (2048-byte) images are read through the file-backed
/// logical media; a raw 2352-byte-sector image is read through the raw
/// media when its first sectors prove the layout. Reads: the first sector,
/// the volume descriptor, the root directory walk the ISO9660 reader
/// already bounds, and SYSTEM.CNF (at most 64 KiB).
fn optical_boot_evidence(
    path: &Path,
    trusted: &TrustedRoots,
    problems: &mut Vec<String>,
) -> Vec<DetectionEvidence> {
    use crate::iso9660::{find_path, looks_like_iso9660, observe_iso9660};
    use crate::logical_media::LogicalMedia;
    use crate::raw_cd_logical_media::{
        looks_like_raw_cd, open_cooked_cd_file_logical_media, open_raw_cd_file_logical_media,
    };

    let Some(head) = read_prefix(path, trusted, 2 * 2352, problems) else {
        return Vec::new();
    };
    // Sega CD: cooked images start with the signature; raw images carry it
    // after the 16-byte sector header.
    if crate::segacd_boot_evidence::looks_like_sega_cd_boot_sector(&head)
        || (head.len() > 0x10
            && crate::segacd_boot_evidence::looks_like_sega_cd_boot_sector(&head[0x10..]))
    {
        return vec![DetectionEvidence {
            source: DetectionSource::Signature,
            conclusive: true,
            platform: "Sega CD",
            detail: "`SEGADISCSYSTEM` boot sector".to_string(),
        }];
    }

    fn system_cnf_evidence<M: LogicalMedia>(
        media: &M,
        problems: &mut Vec<String>,
    ) -> Vec<DetectionEvidence> {
        // The volume descriptor block is read explicitly first so a failed
        // read is recorded as incomplete rather than read as "not ISO9660".
        let mut descriptor = [0u8; 8];
        if media.len() >= 0x8000 + 8 && media.read_at(0x8000, &mut descriptor).is_err() {
            problems.push("volume descriptor read failed".to_string());
            return Vec::new();
        }
        if !looks_like_iso9660(media) {
            return Vec::new();
        }
        let Ok(observation) = observe_iso9660(media) else {
            return Vec::new();
        };
        let Ok(Some(entry)) = find_path(media, &observation, "SYSTEM.CNF") else {
            return Vec::new();
        };
        if entry.is_directory || entry.size as usize > MAX_SYSTEM_CNF_PREFIX {
            return Vec::new();
        }
        let offset = entry.extent_lba as u64 * observation.logical_block_size as u64;
        let mut buf = vec![0u8; entry.size as usize];
        if media.read_at(offset, &mut buf).is_err() {
            problems.push("SYSTEM.CNF read failed".to_string());
            return Vec::new();
        }
        let Some(fact) = crate::playstation_boot_evidence::parse_system_cnf_boot(&buf) else {
            return Vec::new();
        };
        // A PlayStation SYSTEM.CNF boots a `cdrom:`/`cdrom0:` target; a line
        // without one is not the PlayStation layout.
        if fact.executable_path.is_none() {
            return Vec::new();
        }
        let (platform, note) = if fact.boot_key == "BOOT2" {
            ("PS2", "SYSTEM.CNF boots with BOOT2=")
        } else {
            ("PSX", "SYSTEM.CNF boots with BOOT=")
        };
        vec![DetectionEvidence {
            source: DetectionSource::Signature,
            conclusive: true,
            platform,
            detail: note.to_string(),
        }]
    }

    let raw = head.len() >= 2 * 2352 && looks_like_raw_cd(&head);
    match open_cooked_cd_file_logical_media(path) {
        Ok(media) => {
            let evidence = system_cnf_evidence(&media, problems);
            if !evidence.is_empty() {
                return evidence;
            }
        }
        // A raw image has sectors of another size: its length is not a fault.
        Err(error) if raw && error.kind() == std::io::ErrorKind::InvalidData => {}
        Err(error) => problems.push(format!("disc image open: {error}")),
    }
    if raw {
        return match open_raw_cd_file_logical_media(path) {
            Ok(media) => system_cnf_evidence(&media, problems),
            Err(error) => {
                problems.push(format!("raw disc image open: {error:?}"));
                Vec::new()
            }
        };
    }
    Vec::new()
}

/// A refusal that means the host could not read the file (or it changed
/// while being opened), as opposed to a policy refusal (symlink, device,
/// outside the trusted roots) that deliberately yields no evidence. Only the
/// former makes an inspection incomplete.
fn host_failure(refusal: &crate::safe_read::SafeReadRefusal) -> Option<String> {
    use crate::safe_read::SafeReadRefusal;
    match refusal {
        SafeReadRefusal::Unreadable(detail) | SafeReadRefusal::OpenFailed(detail) => {
            Some(detail.clone())
        }
        SafeReadRefusal::ChangedWhileOpening => Some("file changed while being opened".into()),
        _ => None,
    }
}

/// The first `len` bytes of `path` (fewer if the file is shorter), read
/// through the shared read-only policy; `None` on any refusal.
fn read_prefix(
    path: &Path,
    trusted: &TrustedRoots,
    len: usize,
    problems: &mut Vec<String>,
) -> Option<Vec<u8>> {
    let mut file = match crate::safe_read::open_bounded_read(path, trusted) {
        Ok(file) => file,
        Err(refusal) => {
            if let Some(detail) = host_failure(&refusal) {
                problems.push(format!("prefix read: {detail}"));
            }
            return None;
        }
    };
    let available = usize::try_from(file.len()).ok()?.min(len);
    if available == 0 {
        return None;
    }
    let bytes = file.read_exact_at(0, available, len);
    if bytes.is_none() {
        problems.push(format!(
            "prefix read of {available} bytes stopped short or failed"
        ));
    }
    bytes
}

/// Layout evidence from the file's containing directory: one bounded
/// `read_dir` of filenames, plus - for the one rule that needs it - a
/// single bounded read of `dosbox.conf` to verify it structurally rather
/// than trust its name (see [`crate::dosbox_config_evidence`]). Every other
/// layout rule stays filename-only.
fn layout_evidence(path: &Path, trusted: &TrustedRoots) -> Vec<DetectionEvidence> {
    let Some(directory) = containing_directory(path) else {
        return Vec::new();
    };
    let Ok(read_dir) = fs::read_dir(&directory) else {
        return Vec::new();
    };
    // Bounded: a game directory with more entries than this is not going to be
    // identified by its layout anyway.
    const MAX_LAYOUT_ENTRIES: usize = 4096;
    // Lowercased name for matching, real name for the one rule that reads.
    let mut entries: Vec<(String, std::ffi::OsString)> = Vec::new();
    for entry in read_dir.filter_map(Result::ok).take(MAX_LAYOUT_ENTRIES) {
        let real = entry.file_name();
        entries.push((real.to_string_lossy().to_ascii_lowercase(), real));
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let names: Vec<String> = entries.iter().map(|(lower, _)| lower.clone()).collect();

    let mut evidence = Vec::new();
    for platform in PLATFORMS {
        for rule in platform.layout {
            let Some(matched) = matching_layout_file(rule, &names) else {
                continue;
            };

            // Content verification for the DOS `dosbox.conf` rule only:
            // a file with that name is not evidence unless it actually
            // parses as a DOSBox config with a real `[autoexec]` section.
            if matched == "dosbox.conf" && platform.id == "DOS" {
                let Some(detail) = verified_dosbox_conf_detail(&directory, &entries, trusted)
                else {
                    continue;
                };
                evidence.push(DetectionEvidence {
                    source: DetectionSource::Layout,
                    conclusive: DetectionSource::Layout.is_decisive(),
                    platform: platform.id,
                    detail,
                });
                continue;
            }

            evidence.push(DetectionEvidence {
                source: DetectionSource::Layout,
                conclusive: DetectionSource::Layout.is_decisive(),
                platform: platform.id,
                detail: format!("{} (`{matched}`)", rule.description),
            });
        }
    }
    evidence
}

/// One bounded read of the directory's `dosbox.conf`. Returns the evidence
/// detail string only when the file is a structurally valid DOSBox config
/// with a real `[autoexec]` section; `None` (no evidence) for a missing,
/// empty, binary, malformed, or `[autoexec]`-less file.
fn verified_dosbox_conf_detail(
    directory: &Path,
    entries: &[(String, std::ffi::OsString)],
    trusted: &TrustedRoots,
) -> Option<String> {
    let real_name = entries
        .iter()
        .find(|(lower, _)| lower == "dosbox.conf")
        .map(|(_, real)| real.clone())?;
    let config_path = directory.join(real_name);
    let inspection =
        crate::dosbox_config_evidence::inspect_dosbox_config(&config_path, trusted, None);
    let fact = inspection.fact?;
    if !fact.is_verified_dos_layout() {
        return None;
    }
    Some(format!(
        "A verified DOSBox configuration sits alongside the game (`dosbox.conf` with an \
         [autoexec] section, {} command line(s))",
        fact.autoexec_command_lines
    ))
}

fn matching_layout_file(rule: &LayoutRule, names: &[String]) -> Option<String> {
    rule.any_of_files
        .iter()
        .find(|wanted| names.iter().any(|name| name == *wanted))
        .map(|wanted| (*wanted).to_string())
}

/// The directory that would carry layout evidence for `path`: the path itself
/// when it is a directory, otherwise its parent.
fn containing_directory(path: &Path) -> Option<PathBuf> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        return Some(path.to_path_buf());
    }
    path.parent().map(Path::to_path_buf)
}

/// The platform a normalised folder name implies, exposed for callers that
/// already hold a folder name rather than a path.
pub fn platform_for_folder_name(name: &str) -> Option<&'static Platform> {
    folder_alias_with_suffixes(name)
}

/// Whether `hint` normalises to something the registry knows.
pub fn is_known_platform_hint(hint: &str) -> bool {
    canonical_id(hint).is_some()
}

/// The normalised form of a hint, for callers comparing two spellings.
pub fn normalized_hint(hint: &str) -> String {
    normalize_alias(hint)
}

/// Evidence from the shared structural-format layer.
///
/// Distinct from [`signature_evidence`] because a structural format is not a
/// constant at a fixed offset: it is a set of header fields that have to agree
/// with each other and with the file's length. That reasoning lives once, in
/// [`crate::disk_format`], and is consumed here rather than duplicated.
///
/// The folder alias is passed through so the shared result can be honest about
/// agreement and conflict; it does not change what the structure itself proves.
fn structural_format_evidence(
    path: &Path,
    trusted: &TrustedRoots,
    folder_platform: Option<&str>,
    problems: &mut Vec<String>,
) -> Vec<DetectionEvidence> {
    let format_specific = format_specific_evidence(path, trusted, problems);
    if !format_specific.is_empty() {
        return format_specific;
    }

    // Commodore TAP has a self-identifying header. Use its machine byte to
    // distinguish C64/VIC-20
    // from the otherwise shared `.tap` extension; a bare extension remains
    // weak evidence and ZX TAP is not parsed here.
    let is_tap = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("tap"));
    let commodore = if is_tap {
        match crate::commodore_tape::inspect_commodore_tap_file(path, trusted) {
            Ok(observation) => Some(observation),
            Err(crate::commodore_tape::CommodoreTapeError::Read(detail)) => {
                problems.push(format!("Commodore TAP read: {detail}"));
                None
            }
            Err(_) => None,
        }
    } else {
        None
    };
    if let Some(observation) = commodore
        && let Some(platform) = observation.machine.platform_id()
    {
        return vec![DetectionEvidence {
            source: DetectionSource::Signature,
            conclusive: true,
            platform,
            detail: format!(
                "valid C64-TAPE-RAW header version {} identifies {} tape media; pulse data was not decoded",
                observation.version,
                observation.machine.label()
            ),
        }];
    }

    if path
        .extension()
        .and_then(|v| v.to_str())
        .is_some_and(|v| v.eq_ignore_ascii_case("tap"))
    {
        if let Ok(inspection) = crate::oric_media::inspect_oric_file(
            path,
            trusted,
            &std::sync::atomic::AtomicBool::new(false),
        ) {
            return vec![DetectionEvidence {
                source: DetectionSource::Signature,
                conclusive: true,
                platform: "Oric",
                detail: inspection.observation().evidence()[0].detail.clone(),
            }];
        }
        if let Ok(crate::tape_identity::TapeInspection::ZxSpectrum(tape)) =
            crate::tape_identity::inspect_tap_file(path, trusted)
            && tape
                .blocks
                .iter()
                .any(|block| match (&block.kind, &block.header) {
                    (crate::tape_identity::ZxTapBlockKind::Header, Some(header)) => {
                        header.file_type <= 3
                    }
                    (crate::tape_identity::ZxTapBlockKind::Data, _) => block.length >= 16,
                    _ => false,
                })
        {
            return vec![DetectionEvidence {
                source: DetectionSource::Signature,
                conclusive: true,
                platform: "ZX Spectrum",
                detail: format!(
                    "{} TAP blocks passed length and XOR checksum validation; game identity was not checked",
                    tape.blocks.len()
                ),
            }];
        }
        return Vec::new();
    }

    use crate::disk_format::{DiskFormatContext, inspect_disk_format};

    if path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("pkg"))
    {
        if let Ok(fact) = crate::ps3_disc_evidence::observe_pkg_file(path, trusted) {
            return vec![DetectionEvidence {
                source: DetectionSource::Signature,
                conclusive: true,
                platform: "PS3",
                detail: format!(
                    "PS3 PKG fixed header and declared ranges validated ({} item(s))",
                    fact.item_count
                ),
            }];
        }
        return Vec::new();
    }

    let inspected = inspect_disk_format(
        path,
        trusted,
        DiskFormatContext { folder_platform },
        // Detection is already bounded to a few short reads; no caller has a
        // cancellation token to give at this point.
        None,
    );
    let Some(format) = inspected.format else {
        // Not recognised, or refused. Either way no claim is made and detection
        // falls back to folder and extension evidence. A read that stopped
        // short of a range the adapter expected is recorded: the file may be
        // truncated, changed, or the read may have failed, and a caller must
        // not take "no format" as a completed verdict.
        if let Some(crate::disk_format::DiskFormatRefusal::Truncated { offset, wanted }) =
            &inspected.refusal
        {
            problems.push(format!(
                "disk image read stopped short at {offset:#x} (wanted {wanted} bytes)"
            ));
        }
        return Vec::new();
    };
    // D88, HDI, and NHD are shared Japanese-computer disk containers. Their
    // labels and geometry are never platform evidence; folder or later
    // DAT/hash evidence must supply the machine identity.
    if matches!(
        format,
        crate::disk_format::DiskFormat::D88Container
            | crate::disk_format::DiskFormat::HdiContainer
            | crate::disk_format::DiskFormat::NhdContainer
    ) {
        return Vec::new();
    }
    if format == crate::disk_format::DiskFormat::CommodoreCrt {
        return ["Commodore 64", "Commodore 128", "VIC-20"]
            .into_iter()
            .map(|platform| DetectionEvidence {
                source: DetectionSource::Signature,
                conclusive: false,
                platform,
                detail: format!(
                    "{}; CRT cartridge hardware is shared across the Commodore 8-bit family, so folder evidence is required to select a machine",
                    inspected.evidence.first().cloned().unwrap_or_else(|| "CRT structure is internally consistent".to_string())
                ),
            })
            .collect();
    }
    // One evidence item per structural match, carrying the layer's own verdict on
    // whether the structure settles the platform.
    let detail = format!(
        "{} validated from its header structure: {}",
        format.label(),
        inspected
            .evidence
            .first()
            .cloned()
            .unwrap_or_else(|| "structure is internally consistent".to_string())
    );
    if format == crate::disk_format::DiskFormat::AcornDfsDisk {
        return ["BBC Micro", "Acorn Electron"]
            .into_iter()
            .map(|platform| DetectionEvidence {
                source: DetectionSource::Signature,
                conclusive: false,
                platform,
                detail: format!(
                    "{detail}; DFS is shared by the BBC family and Acorn Electron, so this is \
                     family evidence rather than a machine claim"
                ),
            })
            .collect();
    }
    if format == crate::disk_format::DiskFormat::Commodore1541D64 {
        // D64 structure proves shared Commodore 1541 media, not C64/C128/VIC-20.
        return Vec::new();
    }
    let Some(platform) = inspected.platform else {
        // Some valid structures prove a media family but no machine platform
        // (notably Commodore 1541 D64, shared by C64/C128/VIC-20). Keep that
        // evidence in the format layer without fabricating a platform row.
        return Vec::new();
    };
    vec![DetectionEvidence {
        source: DetectionSource::Signature,
        conclusive: inspected.conclusive,
        platform,
        detail,
    }]
}
