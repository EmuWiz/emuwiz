//! EmuTOS for a player who has no usable Atari TOS.
//!
//! EmuTOS is a free replacement for TOS. The player's own TOS always comes
//! first: this module is only asked when there is none Hatari can use, and
//! an image counts as EmuTOS by its SHA-256 alone (the released files of the
//! versions in `hatari_emutos_sha256.txt`), never by its name.
//!
//! EmuWiz neither ships nor downloads it: [`missing_message`] names the
//! official file and the folder it goes in.
//!
//! Which image suits which machine, from EmuTOS's own README files: 192K is
//! for a plain ST (Hatari refuses it on any other machine), 256K for the STE,
//! 512K for the TT and Falcon. 1024K runs anywhere, but some older programs
//! dislike its size, so it comes last.

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use sha2::{Digest, Sha256};

use crate::patch_manager::{
    HatariGameInspection, HatariIdentityState, HatariMachineModel, HatariPathState, HatariProfile,
    HatariProfileDiscoveryRoots, HatariSelectedGameRequest, HatariTosHealth, HatariTosRom,
    discover_hatari_profiles, inspect_hatari_game,
};

/// What the player is told whenever EmuTOS stands in.
pub const NOTICE: &str = "Using EmuTOS, a free replacement; some games need an original TOS.";

/// The official download the player is sent to.
pub const OFFICIAL_SOURCE: &str = "https://sourceforge.net/projects/emutos/files/emutos/1.3/";

/// The official home of Hatari itself.
pub const HATARI_MISSING: &str = "Hatari, the Atari ST emulator EmuWiz uses, is not installed. Install the `hatari` package from your system's software centre, or get it from https://www.hatari-emu.org/, then re-check.";

/// Every released image known: `version KiB language sha256`.
const KNOWN: &str = include_str!("hatari_emutos_sha256.txt");

/// The tested version first, then the newer one, then older ones.
const VERSIONS: [&str; 4] = ["1.3", "1.4", "1.2.1", "1.1.1"];

const MAX_FOLDER_ENTRIES: usize = 512;

/// One EmuTOS image on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmuTos {
    pub path: PathBuf,
    pub version: &'static str,
    pub kib: u16,
    pub language: &'static str,
    pub sha256: &'static str,
}

type Known = (&'static str, u16, &'static str, &'static str);

static TABLE: LazyLock<HashMap<&'static str, Known>> = LazyLock::new(|| {
    let lines = KNOWN.lines();
    // Images made up for tests: a released one is not in this repository.
    #[cfg(test)]
    let lines = lines.chain(tests::made_up());
    lines
        .filter_map(|line| {
            let mut words = line.split(' ');
            let known = (
                words.next()?,
                words.next()?.parse().ok()?,
                words.next()?,
                words.next()?,
            );
            Some((known.3, known))
        })
        .collect()
});

/// Whether these bytes' SHA-256 is a released EmuTOS.
#[must_use]
pub fn is_emutos(sha256: &str) -> bool {
    TABLE.contains_key(sha256.to_ascii_lowercase().as_str())
}

fn sizes_for(machine: HatariMachineModel) -> &'static [u16] {
    match machine {
        HatariMachineModel::St => &[192, 256, 512, 1024],
        HatariMachineModel::Ste => &[256, 512, 1024],
        HatariMachineModel::Tt | HatariMachineModel::Falcon => &[512, 1024],
        HatariMachineModel::Unknown => &[],
    }
}

/// The EmuTOS at `path`, when its bytes are a released one. The answer is
/// kept for the unchanged file.
#[must_use]
pub fn at(path: &Path) -> Option<EmuTos> {
    type Stamp = (u64, u64, u64, i64, i64);
    type Seen = HashMap<PathBuf, (Stamp, Option<&'static str>)>;
    static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Default::default);
    // A package may install a link; what it leads to is what is started.
    let path = std::fs::canonicalize(path).ok()?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
        .ok()?;
    let m = file.metadata().ok()?;
    if !m.is_file() || ![192, 256, 512, 1024].contains(&(m.len() / 1024)) || m.len() % 1024 != 0 {
        return None;
    }
    let stamp = (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
    let held = SEEN
        .lock()
        .ok()
        .and_then(|seen| seen.get(&path).filter(|(at, _)| *at == stamp).copied());
    let sha256 = match held {
        Some((_, answer)) => answer,
        None => {
            let mut bytes = Vec::new();
            file.take(m.len() + 1).read_to_end(&mut bytes).ok()?;
            let digest: String = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let answer = TABLE.get(digest.as_str()).map(|known| known.3);
            if let Ok(mut seen) = SEEN.lock() {
                if seen.len() >= 256 {
                    seen.clear();
                }
                seen.insert(path.clone(), (stamp, answer));
            }
            answer
        }
    }?;
    let (version, kib, language, sha256) = *TABLE.get(sha256)?;
    Some(EmuTos {
        path,
        version,
        kib,
        language,
        sha256,
    })
}

/// The folder the player is told to put EmuTOS in: Hatari's own settings
/// folder, where a TOS is usually kept.
#[must_use]
pub fn folder_to_use(roots: &HatariProfileDiscoveryRoots) -> PathBuf {
    roots.xdg_config_home.join("hatari")
}

/// The folders looked in, not the folders inside them.
fn folders(roots: &HatariProfileDiscoveryRoots) -> Vec<PathBuf> {
    let flatpak = "flatpak/app/org.tuxfamily.Hatari/current/active/files/share/hatari";
    let mut folders = vec![
        folder_to_use(roots),
        roots.xdg_config_home.join("hatari/tos"),
        roots.home.join(".hatari"),
        roots.xdg_data_home.join("hatari"),
        roots.xdg_data_home.join(flatpak),
        roots
            .home
            .join(".var/app/org.tuxfamily.Hatari/config/hatari"),
    ];
    // Tests control PATH; they must not see this machine's own files either.
    if roots.path_override.is_none() {
        folders.extend(
            [
                "/usr/share/hatari",
                "/usr/local/share/hatari",
                "/usr/share/emutos",
                "/usr/share/games/hatari",
            ]
            .map(PathBuf::from),
        );
        folders.push(Path::new("/var/lib").join(flatpak));
    }
    folders
}

/// The languages to prefer, the player's own first. The British image is the
/// PAL one, which most Atari ST games were made for; the American one is NTSC.
fn languages(locale: &str) -> Vec<&str> {
    let locale = locale.split(['.', '@']).next().unwrap_or_default();
    let (language, country) = locale.split_once('_').unwrap_or((locale, ""));
    let own = match (language, country) {
        ("en", "US") => "us",
        ("cs", _) => "cz",
        ("el", _) => "gr",
        ("nb" | "nn", _) => "no",
        ("sv", _) => "se",
        ("de", "CH") => "sg",
        ("uk" | "en" | "C" | "", _) => "uk",
        (other, _) => other,
    };
    vec![own, "uk", "multi", "us"]
}

fn locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn place<T: PartialEq>(order: &[T], value: &T) -> usize {
    order
        .iter()
        .position(|known| known == value)
        .unwrap_or(order.len())
}

/// The best EmuTOS on this machine for `machine`, or `None`.
#[must_use]
pub fn find(machine: HatariMachineModel, roots: &HatariProfileDiscoveryRoots) -> Option<EmuTos> {
    find_for(machine, roots, &locale())
}

fn find_for(
    machine: HatariMachineModel,
    roots: &HatariProfileDiscoveryRoots,
    locale: &str,
) -> Option<EmuTos> {
    let (sizes, languages) = (sizes_for(machine), languages(locale));
    folders(roots)
        .iter()
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flat_map(|entries| entries.flatten().take(MAX_FOLDER_ENTRIES))
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                ["img", "rom", "bin"]
                    .iter()
                    .any(|k| e.eq_ignore_ascii_case(k))
            })
        })
        .filter_map(|path| at(&path))
        .filter(|image| sizes.contains(&image.kib))
        .min_by_key(|image| {
            (
                place(sizes, &image.kib),
                place(&VERSIONS, &image.version),
                place(&languages, &image.language),
                image.path.clone(),
            )
        })
}

/// Whether the profile's own TOS is one Hatari can be given.
#[must_use]
pub fn own_tos_is_usable(tos: &HatariTosRom) -> bool {
    matches!(
        tos.health,
        HatariTosHealth::Verified | HatariTosHealth::PresentUnverified
    )
}

/// Puts `image` in the place of a TOS that is not there. Never replaces one
/// that is: the player's own always comes first. Says whether it was used.
pub fn stand_in(inspection: &mut HatariGameInspection, image: Option<&EmuTos>) -> bool {
    let Some(image) = image.filter(|image| {
        !own_tos_is_usable(&inspection.health.tos)
            && sizes_for(inspection.config.machine.model).contains(&image.kib)
    }) else {
        return false;
    };
    inspection.health.tos = HatariTosRom {
        path: Some(image.path.clone()),
        state: HatariPathState::Present,
        // Known to be EmuTOS; not known to suit the game.
        health: HatariTosHealth::PresentUnverified,
        sha256: Some(image.sha256.into()),
        version: Some(format!("EmuTOS {}", image.version)),
        region: Some(image.language.into()),
    };
    true
}

/// The machine and the TOS a profile's own settings name.
#[must_use]
pub fn machine_of(profile: &HatariProfile) -> HatariMachineModel {
    own(profile).config.machine.model
}

/// See [`machine_of`].
#[must_use]
pub fn tos_path_of(profile: &HatariProfile) -> Option<PathBuf> {
    own(profile).health.tos.path
}

fn own(profile: &HatariProfile) -> HatariGameInspection {
    let request = HatariSelectedGameRequest {
        canonical_platform: Some("AtariST".into()),
        identity_state: HatariIdentityState::Unresolved,
        verified_title: None,
    };
    inspect_hatari_game(profile, &request, &[])
}

/// What to do when there is neither a TOS nor an EmuTOS for `machine`.
#[must_use]
pub fn missing_message(machine: HatariMachineModel, roots: &HatariProfileDiscoveryRoots) -> String {
    let kib = sizes_for(machine).first().copied().unwrap_or(192);
    format!(
        "Hatari needs the Atari ST's system software (TOS) and none was found. EmuTOS is a free replacement that runs many games: download emutos-{kib}k-1.3.zip from its official page, {OFFICIAL_SOURCE}, unpack it, put etos{kib}uk.img in {} (make the folder if it is not there), then re-check. If you have an original TOS, choose it in Hatari instead; some games need one.",
        folder_to_use(roots).display()
    )
}

/// `roots`, with a plain Atari ST profile of EmuWiz's own when Hatari is
/// installed and has never been set up (it writes its settings file only when
/// asked to). A player's own profile is never added to or replaced, and
/// nothing is written into Hatari's folders.
#[must_use]
pub fn roots_with_default_profile(
    mut roots: HatariProfileDiscoveryRoots,
    data_dir: &Path,
) -> HatariProfileDiscoveryRoots {
    if !discover_hatari_profiles(&roots).profiles.is_empty() {
        return roots;
    }
    let file = data_dir.join("hatari-default/hatari.cfg");
    let mut probe = roots.clone();
    probe.explicit_config_roots.push(file.clone());
    let has_program = discover_hatari_profiles(&probe)
        .profiles
        .iter()
        .any(|profile| !profile.executable_candidates.is_empty());
    if !has_program {
        return roots;
    }
    const PLAIN_ST: &str = "[System]\nnModelType = 0\n";
    if std::fs::read_to_string(&file).ok().as_deref() != Some(PLAIN_ST) {
        let written = file
            .parent()
            .ok_or_else(|| "no folder".to_owned())
            .and_then(|folder| std::fs::create_dir_all(folder).map_err(|e| e.to_string()))
            .and_then(|()| super::game_working_copy::replace_whole(&file, PLAIN_ST.as_bytes()));
        if written.is_err() {
            return roots;
        }
    }
    roots.explicit_config_roots.push(file);
    roots
}

/// [`HatariProfileDiscoveryRoots::from_environment`] for a launch: with
/// EmuWiz's plain profile when the player has none.
pub fn launch_roots() -> Result<HatariProfileDiscoveryRoots, String> {
    let roots = HatariProfileDiscoveryRoots::from_environment().map_err(|e| e.to_string())?;
    Ok(match crate::app_dirs::data_dir() {
        Ok(data) => roots_with_default_profile(roots, &data),
        Err(_) => roots,
    })
}

#[cfg(test)]
#[path = "hatari_emutos_tests.rs"]
pub(crate) mod tests;
