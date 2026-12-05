//! Where save backups go, and how many automatic ones are kept.
//!
//! One setting for every save feature that makes snapshots. The folder chosen
//! (another disk, a mounted network folder) is marked when it is chosen, and
//! used only while that mark is there: the empty folder an unplugged drive or
//! an unmounted share leaves behind is never mistaken for it.

use super::SaveSnapshot;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Whether a chosen folder is used at all. Not yet: one that stopped answering
/// half way through a backup would hold up every other backup and restore.
/// What was chosen is kept, and neither read nor written.
pub const IN_USE: bool = false;
const OFF: &str = "copying backups to another folder is turned off for now";

/// In the EmuWiz config folder.
pub const SETTINGS_FILE: &str = "save-backups.json";
const MARK: &str = ".emuwiz-save-backups.json";
const FOLDER: &str = "EmuWiz save backups";
/// A disconnected network folder can take minutes to say so.
const PATIENCE: Duration = Duration::from_secs(10);
/// Begins the id of every snapshot EmuWiz made by itself.
const AUTOMATIC: &str = "auto-";
/// A backup is the whole save, not what changed in it.
pub const DEFAULT_KEEP: usize = 3;
/// Snes9x save-choice backups kept of one game unless the person says otherwise.
pub const DEFAULT_SAVE_CHOICE_KEEP: usize = 10;
/// Beside an automatic backup the person asked to have.
const ASKED_FOR: &str = "asked-for";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `None`: EmuWiz's own data folder.
    pub destination: Option<Destination>,
    /// Back up by itself when a game ends with changed progress.
    pub automatic: bool,
    /// How many automatic backups of one save are kept in each place.
    pub keep: usize,
    /// How many backups EmuWiz made before a Snes9x save choice are kept of
    /// one game; `None` keeps them all.
    pub save_choice_keep: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Destination {
    pub folder: PathBuf,
    /// What the folder's mark says.
    pub mark: String,
}

#[derive(Serialize, Deserialize)]
struct Mark {
    mark: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            destination: None,
            automatic: true,
            keep: DEFAULT_KEEP,
            save_choice_keep: Some(DEFAULT_SAVE_CHOICE_KEEP),
        }
    }
}

impl Settings {
    /// The chosen folder, while chosen folders are used.
    pub fn destination_in_use(&self) -> Option<Destination> {
        self.destination.clone().filter(|_| IN_USE)
    }
}

pub fn settings_path() -> Result<PathBuf, String> {
    crate::app_dirs::config_path(SETTINGS_FILE)
        .map_err(|e| format!("EmuWiz settings folder unavailable: {e}"))
}

/// A missing file is the default. A damaged one is an error, so a backup is
/// never quietly put somewhere else.
pub fn load(path: &Path) -> Result<Settings, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("{} is damaged: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

pub fn store(path: &Path, settings: &Settings) -> Result<(), String> {
    use std::io::Write;
    let fail = |e: std::io::Error| format!("cannot save {}: {e}", path.display());
    let parent = path.parent().ok_or("the settings have no folder")?;
    std::fs::create_dir_all(parent).map_err(fail)?;
    let bytes = serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(fail)?;
    file.write_all(&bytes).map_err(fail)?;
    file.as_file().sync_all().map_err(fail)?;
    file.persist(path).map_err(|e| fail(e.error))?;
    Ok(())
}

/// Marks `folder` as the destination. A mark already there (the folder was
/// used before) is kept, and its backups are found again.
/// Never `never` or a folder inside it.
pub fn choose(folder: &Path, never: &[PathBuf]) -> Result<Destination, String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if !(IN_USE || cfg!(test)) {
        return Err(OFF.into());
    }
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let folder = &real(folder);
    for other in never {
        if folder.starts_with(real(other)) {
            return Err(format!(
                "{} is inside {}, which backups must not be written to",
                folder.display(),
                other.display()
            ));
        }
    }
    let path = folder.join(MARK);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path);
    match written {
        Ok(mut file) => {
            let mut random = [0u8; 16];
            std::fs::File::open("/dev/urandom")
                .and_then(|mut source| std::io::Read::read_exact(&mut source, &mut random))
                .map_err(|e| e.to_string())?;
            let mark = Mark {
                mark: random.iter().map(|b| format!("{b:02x}")).collect(),
            };
            let text = serde_json::to_vec(&mark).map_err(|e| e.to_string())?;
            let kept = file.write_all(&text).and_then(|()| file.sync_all());
            if let Err(error) = kept {
                let _ = std::fs::remove_file(&path);
                return Err(format!("cannot write in {}: {error}", folder.display()));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("cannot write in {}: {e}", folder.display())),
    }
    Ok(Destination {
        folder: folder.to_path_buf(),
        mark: read_mark(folder)?,
    })
}

fn read_mark(folder: &Path) -> Result<String, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut text = String::new();
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(folder.join(MARK))
        .and_then(|file| file.take(4096).read_to_string(&mut text))
        .map_err(|e| format!("not connected, or not the folder that was chosen ({e})"))?;
    serde_json::from_str::<Mark>(&text)
        .map(|mark| mark.mark)
        .map_err(|_| "its mark is damaged".to_string())
}

/// Where snapshots go on a connected destination; why not, otherwise. Never
/// waits longer than a few seconds.
pub fn available(destination: &Destination) -> Result<PathBuf, String> {
    if !(IN_USE || cfg!(test)) {
        return Err(OFF.into());
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let wanted = destination.clone();
    std::thread::Builder::new()
        .name("save-backup-destination".into())
        .spawn(move || {
            let _ = sender.send(match read_mark(&wanted.folder) {
                Ok(mark) if mark == wanted.mark => Ok(wanted.folder.join(FOLDER)),
                Ok(_) => Err("another folder is there now".to_string()),
                Err(why) => Err(why),
            });
        })
        .map_err(|e| e.to_string())?;
    receiver
        .recv_timeout(PATIENCE)
        .unwrap_or_else(|_| Err("it does not answer".into()))
        .map_err(|why| format!("{}: {why}", destination.folder.display()))
}

/// An id for a snapshot EmuWiz makes by itself.
pub fn automatic_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{AUTOMATIC}{}-{:09}", now.as_secs(), now.subsec_nanos())
}

pub fn is_automatic(snapshot: &SaveSnapshot) -> bool {
    snapshot.manifest.snapshot_id.starts_with(AUTOMATIC) && not_asked_for(snapshot)
}

/// Whether `snapshot` is known not to carry the person's "keep this" mark.
pub fn not_asked_for(snapshot: &SaveSnapshot) -> bool {
    // Only a mark that is known not to be there.
    std::fs::symlink_metadata(snapshot.storage_path.join(ASKED_FOR))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// From now on `snapshot` counts as one the person made, and stays.
pub(crate) fn ask_for(snapshot: &SaveSnapshot) -> std::io::Result<()> {
    let path = snapshot.storage_path.join(ASKED_FOR);
    match std::fs::File::create_new(path).and_then(|file| file.sync_all()) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        done => done,
    }?;
    std::fs::File::open(&snapshot.storage_path)?.sync_all()
}

/// Removes the oldest automatic snapshots in `snapshots` (all of one save)
/// that are under `root`, beyond the newest `keep`. Snapshots the person made
/// are never removed, nor the newest one, nor anything that is not exactly
/// where such a snapshot is kept. Returns how many are gone.
/// `newest` is the one just made, whatever the clock says now.
pub fn prune(
    root: &Path,
    mut snapshots: Vec<SaveSnapshot>,
    keep: usize,
    newest: Option<&str>,
) -> usize {
    snapshots.retain(is_automatic);
    remove_oldest(root, snapshots, keep.max(1), newest)
}

/// As [`prune`], for snapshots of one save that EmuWiz made by itself under
/// another name (Snes9x's save choices): the caller decides which those are.
/// Snapshots the person asked to keep are still never removed, nor `newest`,
/// nor anything that is not exactly where such a snapshot is kept.
/// Unlike [`prune`], `keep` may be 0: then every one given is removed.
pub fn remove_oldest(
    root: &Path,
    mut snapshots: Vec<SaveSnapshot>,
    keep: usize,
    newest: Option<&str>,
) -> usize {
    snapshots.retain(|s| {
        not_asked_for(s)
            && s.storage_path.parent().and_then(Path::parent) == Some(root)
            && s.storage_path.file_name().and_then(|n| n.to_str())
                == Some(s.manifest.snapshot_id.as_str())
    });
    snapshots.sort_by(|a, b| {
        let order = |s: &SaveSnapshot| {
            let id = s.manifest.snapshot_id.clone();
            (
                newest == Some(id.as_str()),
                s.manifest.snapshot_unix_seconds,
                id,
            )
        };
        order(b).cmp(&order(a))
    });
    let mut gone = 0;
    for snapshot in snapshots.iter().skip(keep) {
        let path = &snapshot.storage_path;
        let is_folder = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        // Out of the list first, so one that is half removed is never used.
        let hidden = path.with_file_name(format!(".{}.removing", snapshot.manifest.snapshot_id));
        if is_folder
            && std::fs::rename(path, &hidden).is_ok()
            && std::fs::remove_dir_all(&hidden).is_ok()
        {
            gone += 1;
        }
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_marked_folder_counts_as_the_destination() {
        let dir = tempfile::tempdir().unwrap();
        let drive = dir.path().join("drive");
        std::fs::create_dir(&drive).unwrap();
        let chosen = choose(&drive, &[]).unwrap();
        assert!(available(&chosen).unwrap().starts_with(&drive));
        assert_eq!(
            choose(&drive, &[]).unwrap(),
            chosen,
            "the same folder again"
        );
        // Unplugged: an empty mount point, then another drive.
        std::fs::rename(&drive, dir.path().join("away")).unwrap();
        assert!(available(&chosen).is_err());
        std::fs::create_dir(&drive).unwrap();
        assert!(available(&chosen).unwrap_err().contains("not connected"));
        choose(&drive, &[]).unwrap();
        assert!(available(&chosen).unwrap_err().contains("another folder"));
        assert!(choose(&dir.path().join("missing"), &[]).is_err());
        let games = dir.path().join("games");
        std::fs::create_dir_all(games.join("inside")).unwrap();
        for inside in [games.clone(), games.join("inside")] {
            assert!(choose(&inside, std::slice::from_ref(&games)).is_err());
            assert_eq!(
                std::fs::read_dir(&inside)
                    .unwrap()
                    .flatten()
                    .filter(|e| e.path().is_file())
                    .count(),
                0
            );
        }
    }

    #[test]
    fn a_folder_chosen_before_is_kept_and_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE);
        let chosen = Settings {
            destination: Some(Destination {
                folder: "/mnt/backup".into(),
                mark: "00".into(),
            }),
            ..Settings::default()
        };
        store(&path, &chosen).unwrap();
        let mut settings = load(&path).unwrap();
        assert_eq!(settings.destination_in_use(), None);
        // Another setting changed meanwhile.
        settings.keep = 3;
        store(&path, &settings).unwrap();
        assert_eq!(load(&path).unwrap().destination, chosen.destination);
    }

    #[test]
    fn settings_are_kept_and_damage_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config").join(SETTINGS_FILE);
        assert_eq!(load(&path).unwrap(), Settings::default());
        let settings = Settings {
            destination: Some(Destination {
                folder: "/mnt/backup".into(),
                mark: "00".into(),
            }),
            automatic: false,
            keep: 3,
            save_choice_keep: None,
        };
        store(&path, &settings).unwrap();
        assert_eq!(load(&path).unwrap(), settings);
        std::fs::write(&path, "{").unwrap();
        assert!(load(&path).unwrap_err().contains("damaged"));
    }
}
