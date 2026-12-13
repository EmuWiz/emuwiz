//! Super Nintendo Satellaview broadcasts (`.bs`).
//!
//! A broadcast was received into the Satellaview's memory pack and started
//! from the BS-X cartridge, so it cannot run alone: RetroArch's Snes9x core
//! starts it through the player's own Satellaview BIOS, a 1 MiB file that must
//! be named exactly [`BIOS_NAME`] in RetroArch's system folder. Without it the
//! core only says "ROM loading failed", so the file is looked for before Play.
//!
//! The header check is the one Snes9x's libretro core makes
//! (`libretro/libretro.cpp`, `is_bsx`): a file it does not accept is started
//! as an ordinary cartridge and shows nothing useful.

use std::path::{Path, PathBuf};

use crate::emulator_environment::retroarch::{PathPurpose, ProfileRef, RetroArchEnvironmentReport};
use crate::launch::planning::{LaunchPlan, LaunchTarget, summarize};
use crate::launch::{LaunchBlocker, LaunchBlockerKind, LaunchReadiness};

pub const PLATFORM: &str = "SNES";
pub const CORE: &str = "snes9x";
pub const BIOS_NAME: &str = "BS-X.bin";
pub const BIOS_BYTES: u64 = 0x10_0000;
/// The end of the furthest header the core looks at.
const HEAD_BYTES: usize = 0x1_0000;
const BIOS_REFUSAL: &str =
    "This is a Satellaview broadcast, which starts from your own Satellaview BIOS";
const NO_HEADER: &str = "This .bs file has no Satellaview broadcast header, so it is damaged, incomplete or another kind of file. Snes9x cannot start it as a broadcast. Try another copy of the broadcast.";
const OTHER_EMULATOR: &str = "Satellaview broadcasts are played with RetroArch's Snes9x core. Choose RetroArch with Snes9x for this game.";

/// What the first bytes of a `.bs` file say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Broadcast {
    Valid,
    NoHeader,
}

/// `None` when the file is not a `.bs` file (or a ZIP holding one), or cannot
/// be read. Reads at most the first 64 KiB of the broadcast.
pub fn inspect(path: &Path) -> Option<Broadcast> {
    use std::io::Read;
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let head = match extension.as_str() {
        "bs" => {
            let file =
                crate::safe_read::open_bounded_read(path, &crate::safe_read::TrustedRoots::none())
                    .ok()?
                    .into_file();
            let mut head = Vec::new();
            file.take(HEAD_BYTES as u64).read_to_end(&mut head).ok()?;
            head
        }
        "zip" => {
            let (format, head) =
                crate::zip_cartridge_stage::zip_cartridge_member_head(path, PLATFORM, HEAD_BYTES)?;
            if format != "bs" {
                return None;
            }
            head
        }
        _ => return None,
    };
    Some(if has_header(&head) {
        Broadcast::Valid
    } else {
        Broadcast::NoHeader
    })
}

fn has_header(head: &[u8]) -> bool {
    [0x7fc0, 0xffc0]
        .iter()
        .any(|&at| head.get(at..at + 32).is_some_and(is_broadcast_header))
}

fn is_broadcast_header(header: &[u8]) -> bool {
    let (available, month, day, map, maker) =
        (header[21], header[22], header[23], header[24], header[26]);
    let common = matches!(maker, 0x33 | 0xff)
        && (available == 0 || available & 131 == 128)
        && matches!(map, 0x20 | 0x21 | 0x30 | 0x31);
    if !common || (month == 0 && day == 0) {
        return false;
    }
    (month == 0xff && day == 0xff) || (month & 0xf == 0 && month >> 4 <= 12)
}

/// Where RetroArch looks for the BIOS: its configured system folder, or
/// `system` beside its settings when none is configured.
pub fn bios_path(report: &RetroArchEnvironmentReport, profile: ProfileRef) -> Option<PathBuf> {
    let found = report.profiles.iter().find(|candidate| {
        candidate.profile_kind == profile.profile_kind && candidate.scope == profile.scope
    })?;
    let folder = found
        .paths
        .iter()
        .find(|path| path.purpose == PathPurpose::System)
        .and_then(|path| path.resolved_path.as_ref())
        .filter(|path| !path.lossy)
        .map(|path| PathBuf::from(&path.display))
        .or_else(|| {
            (!found.config_file.path.lossy)
                .then(|| Path::new(&found.config_file.path.display).parent())
                .flatten()
                .map(|folder| folder.join("system"))
        })?;
    Some(folder.join(BIOS_NAME))
}

/// The refusal when the core finds a BIOS of `size` bytes (`None`: none).
fn bios_refusal(system_bios: &Path, size: Option<u64>) -> Option<String> {
    let problem = match size {
        Some(BIOS_BYTES) => return None,
        Some(_) => "the file EmuWiz found is not the 1 MB Satellaview BIOS",
        None => "it is not there",
    };
    Some(format!(
        "{BIOS_REFUSAL}. It must be named exactly {BIOS_NAME} in RetroArch's system folder ({}); {problem}. Put your copy there, then check this game again.",
        system_bios.parent().unwrap_or(system_bios).display()
    ))
}

/// Whether a blocker's text is [`bios_refusal`]'s.
pub fn is_bios_refusal(detail: &str) -> bool {
    detail.starts_with(BIOS_REFUSAL)
}

/// The size of the BIOS the core would open: the one beside a loose broadcast
/// comes first, then the system folder's. `size` gives the size of a file
/// (`Some(None)`: no such file; `None`: not known yet).
fn bios_found(
    content: Option<&Path>,
    system_bios: &Path,
    size: &impl Fn(&Path) -> Option<Option<u64>>,
) -> Option<Option<u64>> {
    let beside = content
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("bs"))
        })
        .map(|path| path.with_file_name(BIOS_NAME));
    if let Some(beside) = beside
        && let Some(found) = size(&beside)?
    {
        return Some(Some(found));
    }
    size(system_bios)
}

/// The launch-time check, reading the file and the BIOS's size now. `None`
/// for everything that is not a Satellaview broadcast, and when it may start.
pub(crate) fn launch_refusal(
    content: &Path,
    platform_id: &str,
    core_stem: &str,
    report: &RetroArchEnvironmentReport,
    profile: ProfileRef,
) -> Option<(LaunchBlockerKind, String)> {
    if platform_id != PLATFORM {
        return None;
    }
    let broadcast = inspect(content)?;
    let size = |path: &Path| {
        let metadata = std::fs::metadata(path).ok().filter(|found| found.is_file());
        Some(metadata.map(|found| found.len()))
    };
    let system = bios_path(report, profile);
    let found = system
        .as_deref()
        .and_then(|system| Some((system, bios_found(Some(content), system, &size)?)));
    refusal(broadcast, core_stem, found)
}

/// `bios` is where the system folder's BIOS belongs, and the size of the one
/// the core would open; `None` when that is not known, so nothing is claimed.
fn refusal(
    broadcast: Broadcast,
    core_stem: &str,
    bios: Option<(&Path, Option<u64>)>,
) -> Option<(LaunchBlockerKind, String)> {
    if broadcast == Broadcast::NoHeader {
        return Some((LaunchBlockerKind::ContentNotResolved, NO_HEADER.into()));
    }
    if core_stem != CORE {
        return Some((LaunchBlockerKind::ContentNotResolved, OTHER_EMULATOR.into()));
    }
    let (system, size) = bios?;
    bios_refusal(system, size).map(|detail| (LaunchBlockerKind::RequiredFirmwareMissing, detail))
}

/// Shows the same refusals before Play. `broadcast` is [`inspect`]'s answer
/// for this game, and `size` gives the size of a file (`Some(None)`: there is
/// none; `None`: not known yet).
pub fn apply(
    plan: &mut LaunchPlan,
    report: &RetroArchEnvironmentReport,
    broadcast: Broadcast,
    size: impl Fn(&Path) -> Option<Option<u64>>,
) {
    if plan.platform_id.as_deref() != Some(PLATFORM) {
        return;
    }
    for candidate in &mut plan.candidates {
        let found = match &candidate.target {
            LaunchTarget::RetroArchCore {
                profile, core_stem, ..
            } => {
                let system = bios_path(report, *profile);
                let content = candidate.content.resolved_path.as_deref();
                let bios = system
                    .as_deref()
                    .and_then(|system| Some((system, bios_found(content, system, &size)?)));
                refusal(broadcast, core_stem, bios)
            }
            LaunchTarget::Standalone { .. } => refusal(broadcast, "", None),
        };
        if let Some((kind, detail)) = found {
            candidate
                .blockers
                .insert(0, LaunchBlocker::new(kind, detail));
            candidate.readiness = LaunchReadiness::Blocked;
        }
    }
    plan.summary = summarize(&plan.candidates);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up broadcast: nothing but the header fields the check reads.
    fn broadcast(at: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x1_0000];
        bytes[at + 22] = 0x50;
        bytes[at + 23] = 0x20;
        bytes[at + 24] = 0x20;
        bytes[at + 26] = 0x33;
        bytes
    }

    #[test]
    fn a_broadcast_is_known_by_its_own_header_loose_or_zipped() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        for (name, at) in [("lo.bs", 0x7fc0), ("hi.bs", 0xffc0)] {
            let path = dir.path().join(name);
            std::fs::write(&path, broadcast(at)).unwrap();
            assert_eq!(inspect(&path), Some(Broadcast::Valid), "{name}");
        }
        let other = dir.path().join("notes.bs");
        std::fs::write(&other, vec![b'x'; 0x1_0000]).unwrap();
        assert_eq!(inspect(&other), Some(Broadcast::NoHeader));
        let short = dir.path().join("short.bs");
        std::fs::write(&short, b"x").unwrap();
        assert_eq!(inspect(&short), Some(Broadcast::NoHeader));
        let cartridge = dir.path().join("game.sfc");
        std::fs::write(&cartridge, broadcast(0x7fc0)).unwrap();
        assert_eq!(inspect(&cartridge), None);

        let zip = dir.path().join("broadcast.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        writer
            .start_file("Broadcast.bs", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&broadcast(0x7fc0)).unwrap();
        writer.finish().unwrap();
        assert_eq!(inspect(&zip), Some(Broadcast::Valid));
    }

    #[test]
    fn a_missing_or_wrong_bios_is_named_with_its_folder_and_a_present_one_passes() {
        let bios = Path::new("/ra/system/BS-X.bin");
        let refuse = |size| refusal(Broadcast::Valid, CORE, Some((bios, size)));
        assert_eq!(refuse(Some(BIOS_BYTES)), None);
        for size in [None, Some(512)] {
            let (kind, detail) = refuse(size).unwrap();
            assert_eq!(kind, LaunchBlockerKind::RequiredFirmwareMissing);
            assert!(
                detail.contains("BS-X.bin") && detail.contains("/ra/system"),
                "{detail}"
            );
            assert!(is_bios_refusal(&detail));
        }
        let (_, detail) = refusal(Broadcast::Valid, "bsnes", None).unwrap();
        assert!(detail.contains("Snes9x"));
        let (_, detail) = refusal(Broadcast::NoHeader, CORE, None).unwrap();
        assert!(detail.contains("no Satellaview broadcast header"));
    }

    #[test]
    fn a_bios_beside_a_loose_broadcast_counts_as_it_does_for_the_core() {
        let system = Path::new("/ra/system/BS-X.bin");
        let size = |path: &Path| Some((path == Path::new("/games/BS-X.bin")).then_some(BIOS_BYTES));
        let found = |content: &str| bios_found(Some(Path::new(content)), system, &size);
        assert_eq!(found("/games/x.bs"), Some(Some(BIOS_BYTES)));
        assert_eq!(found("/games/x.zip"), Some(None));
        assert_eq!(bios_found(None, system, &|_: &Path| None), None);
    }

    #[test]
    fn bs_files_belong_to_the_super_nintendo() {
        let snes = crate::platform::PLATFORMS
            .iter()
            .find(|platform| platform.id == PLATFORM)
            .unwrap();
        assert!(snes.strong_extensions.contains(&"bs"));
        assert!(snes.folder_aliases.contains(&"satellaview"));
        assert_eq!(
            crate::game_identity::supported_loose_rom_format(
                Path::new("x.bs"),
                crate::game_identity::IdentityPlatform::Snes
            ),
            Some("bs")
        );
    }
}
