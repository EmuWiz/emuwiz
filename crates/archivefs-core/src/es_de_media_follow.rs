//! ES-DE's downloaded artwork follows a game EmuWiz renamed or moved.
//!
//! ES-DE keeps scraped media as
//! `<media>/<system>/<type>/<path of the game in its system folder, without
//! the extension>.<ext>` (covers, screenshots, videos, marquees, manuals and
//! the rest), found by name. When a game is renamed or moved within its
//! system's ROM folder, each such file is renamed to the new name, with a
//! no-replace rename: nothing is ever overwritten, copied or deleted.
//!
//! Nothing is guessed. A file is left where it is, and the reason reported,
//! when its new name is taken, when another game file in the ROM folder
//! shares the old name (the art may be that game's), when two moved games
//! share it, when the gamelist names the file (an explicit tag, which would
//! then point at nothing), when it is not a regular file, or when the game
//! left its system's ROM folder. Nothing is renamed while ES-DE may be open.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::dat::rename_apply::noclobber::{NoClobberError, rename_noreplace};
use crate::emulator_environment::es_de_metadata::{
    MAX_SYSTEM_DIRECTORIES, configured_media_directory, read_bounded_gamelist,
};
use crate::es_de_gamelist_relink::es_de_root;
use crate::retroarch_playlist_relink::RelinkReport;

/// Where ES-DE keeps downloaded media: its `MediaDirectory` setting, else
/// `<ES-DE>/downloaded_media`.
pub fn media_root(home: &Path) -> PathBuf {
    let es_de = es_de_root(home);
    configured_media_directory(&es_de).unwrap_or_else(|| es_de.join("downloaded_media"))
}

/// The folders a relative name in an ES-DE gamelist tag may start from: the
/// system's ROM folders (where ES-DE reads `./`), the gamelist's own folder,
/// ES-DE's folder and the system's media folder.
pub fn tag_bases(
    media_root: &Path,
    gamelists: &Path,
    roots: &[PathBuf],
    system: &str,
) -> Vec<PathBuf> {
    let mut bases: Vec<PathBuf> = roots.iter().map(|root| root.join(system)).collect();
    bases.push(gamelists.join(system));
    if let Some(es_de) = gamelists.parent() {
        bases.push(es_de.to_path_buf());
    }
    bases.push(media_root.join(system));
    bases
}

/// The renames artwork would need for `moves`, and the files left alone
/// with why. Read only.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MediaPlan {
    pub renames: Vec<(PathBuf, PathBuf)>,
    /// Each rename's file identity (device, inode, size), in order.
    pub identities: Vec<(u64, u64, u64)>,
    pub refused: Vec<(PathBuf, String)>,
    /// Media named for another game file that still has the old name (and
    /// so is that file's, not the renamed game's): never moved, not a
    /// refusal.
    pub not_ours: usize,
    /// Files an Undo could not put back only because another file sits at
    /// the old name (a ring of games that trade names, its other part not
    /// back yet): still owed, so the rename's mark stays until they are back.
    pub blocked: Vec<PathBuf>,
}

/// A file's identity: device, inode and size. A rename keeps all three.
pub fn identity(path: &Path) -> Option<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.file_type()
        .is_file()
        .then(|| (meta.dev(), meta.ino(), meta.size()))
}

/// The Undo of recorded renames: each (from, to, identity) is moved back
/// from `to` to `from` only when the file at `to` is still the very file
/// that was renamed and `from` is free. Nothing is planned from names: an
/// unrelated file at either name is never touched. A file already back is
/// passed over; one changed or replaced since is left, with why.
pub fn undo_plan(recorded: &[(PathBuf, PathBuf, (u64, u64, u64))]) -> MediaPlan {
    let mut plan = MediaPlan::default();
    for (from, to, id) in recorded {
        let at_to = identity(to);
        if at_to.is_none() && identity(from) == Some(*id) {
            continue; // already back
        }
        let mut in_the_way = false;
        let why = if at_to.is_none() {
            Some(format!(
                "{} is no longer there, so nothing was moved back",
                to.display()
            ))
        } else if at_to != Some(*id) {
            Some(format!(
                "{} was changed or replaced since it was renamed, so it was left as it is",
                to.display()
            ))
        } else if std::fs::symlink_metadata(from).is_ok() {
            in_the_way = true;
            Some(format!(
                "{} is taken by another file, which was kept, so this file was left as it is",
                from.display()
            ))
        } else {
            None
        };
        match why {
            Some(why) => {
                if in_the_way {
                    plan.blocked.push(to.clone());
                }
                plan.refused.push((to.clone(), why));
            }
            None => {
                plan.renames.push((to.clone(), from.clone()));
                plan.identities.push(*id);
            }
        }
    }
    plan
}

/// A game's place in its system folder: (system, path inside it).
fn in_system(path: &Path, roots: &[PathBuf]) -> Option<(PathBuf, String, PathBuf)> {
    roots.iter().find_map(|root| {
        let rest = path.strip_prefix(root).ok()?;
        let mut parts = rest.components();
        let system = parts.next()?.as_os_str().to_str()?.to_string();
        let inside = parts.as_path().to_path_buf();
        (!inside.as_os_str().is_empty()).then(|| (root.clone(), system, inside))
    })
}

fn stem(path: &Path) -> Option<OsString> {
    path.file_stem().map(OsString::from)
}

/// Every type folder (`covers`, `videos`, ...) under `<media>/<system>`.
fn type_folders(media_root: &Path, system: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(media_root.join(system)) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    folders.sort();
    folders.truncate(MAX_SYSTEM_DIRECTORIES);
    folders
}

/// Entries of `dir` whose name without its extension is exactly `stem`.
fn named(dir: &Path, stem_name: &OsString) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| stem(path).as_ref() == Some(stem_name))
        .collect();
    found.sort();
    found
}

/// The artwork for a game at `game` (a path inside a system folder of one of
/// `roots`): every file under `<media>/<system>/<type>/` with its name.
pub fn artwork_of(media_root: &Path, roots: &[PathBuf], game: &Path) -> Vec<PathBuf> {
    let Some((_, system, inside)) = in_system(game, roots) else {
        return Vec::new();
    };
    let Some(stem_name) = stem(&inside) else {
        return Vec::new();
    };
    let parent = inside.parent().unwrap_or(Path::new(""));
    type_folders(media_root, &system)
        .iter()
        .flat_map(|folder| named(&folder.join(parent), &stem_name))
        .collect()
}

/// Plans the artwork renames for `moves`. `gamelists` is ES-DE's gamelists
/// folder (a file it names is left alone).
pub fn plan(
    media_root: &Path,
    gamelists: &Path,
    roots: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> MediaPlan {
    let mut plan = MediaPlan::default();
    let systems =
        crate::es_de_gamelist_relink::es_de_systems(gamelists.parent().unwrap_or(gamelists), roots);
    // Old (system, path without extension) of each move, to find two moved
    // games that share artwork.
    let mut shared: BTreeMap<(String, PathBuf), usize> = BTreeMap::new();
    for old in moves.keys() {
        if let Some((_, system, inside)) = in_system(old, roots) {
            *shared
                .entry((system, inside.with_extension("")))
                .or_default() += 1;
        }
    }
    let mut gamelist_text: BTreeMap<
        String,
        std::rc::Rc<(String, Option<crate::es_de_media_tags::TagIndex>)>,
    > = BTreeMap::new();
    let mut taken: BTreeSet<PathBuf> = BTreeSet::new();
    for (old, new) in moves {
        let files = artwork_of(media_root, roots, old);
        if files.is_empty() {
            continue;
        }
        let refuse = |plan: &mut MediaPlan, why: String| {
            for file in &files {
                plan.refused.push((file.clone(), why.clone()));
            }
        };
        let Some((root, system, old_inside)) = in_system(old, roots) else {
            continue;
        };
        // The system the game is in now: the same one, or (moved to another
        // system's folder) that system, when ES-DE has a gamelist folder
        // for it.
        let (new_system, new_inside) = match new.strip_prefix(root.join(&system)) {
            Ok(inside) => (system.clone(), inside.to_path_buf()),
            // Moved to another system ES-DE reads (from its configuration
            // or EmuWiz's reviewed table): the artwork goes to that system's
            // media folders, created if needed.
            Err(_) => match crate::es_de_gamelist_relink::cross_system(&systems, old, new) {
                Ok(Some((_, to, inside))) => (to.name.clone(), inside),
                Ok(None) => {
                    refuse(
                        &mut plan,
                        "the game left ES-DE's ROM folder, so its artwork keeps the old name"
                            .to_string(),
                    );
                    continue;
                }
                Err(why) => {
                    refuse(
                        &mut plan,
                        format!("{why}, so the artwork was left in {system}"),
                    );
                    continue;
                }
            },
        };
        let new_inside = new_inside.as_path();
        let (Some(old_stem), Some(new_stem)) = (stem(&old_inside), stem(new_inside)) else {
            continue;
        };
        let old_key = old_inside.with_file_name(&old_stem);
        let new_key = new_inside.with_file_name(&new_stem);
        if old_key == new_key && new_system == system {
            continue;
        }
        if shared
            .get(&(system.clone(), old_inside.with_extension("")))
            .is_some_and(|count| *count > 1)
        {
            refuse(
                &mut plan,
                "two moved games share this artwork's name, so it was left as it was".into(),
            );
            continue;
        }
        // Another game file left in the ROM folder with the same name may
        // own this artwork.
        let rom_folder = old.parent().unwrap_or(Path::new(""));
        if let Some(other) = named(rom_folder, &old_stem)
            .into_iter()
            .find(|path| path != old && path != new)
        {
            refuse(
                &mut plan,
                format!(
                    "{} has the same name and may own this artwork, so it was left as it was",
                    other.display()
                ),
            );
            continue;
        }
        // Another game in the folder the game is in now with the same new
        // name would share the renamed artwork.
        if let Some(other) = new.parent().and_then(|folder| {
            named(folder, &new_stem)
                .into_iter()
                .find(|path| path != new && path != old)
        }) {
            refuse(
                &mut plan,
                format!(
                    "{} already has the new name and would share this artwork, so it was left as it was",
                    other.display()
                ),
            );
            continue;
        }
        // The gamelist as written and with its character references read
        // (`&amp;` is `&`), so a tag naming a file is always seen.
        // Read and parsed once per gamelist, however many pictures follow.
        let mut load = |name: &str| {
            gamelist_text
                .entry(name.to_string())
                .or_insert_with(|| {
                    let raw = read_bounded_gamelist(&gamelists.join(name).join("gamelist.xml"))
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                        .unwrap_or_default();
                    let decoded = crate::es_de_gamelist_relink::decode(&raw).unwrap_or_default();
                    let index = if raw.is_empty() {
                        None
                    } else {
                        crate::es_de_media_tags::TagIndex::new(raw.clone())
                    };
                    std::rc::Rc::new((format!("{raw}\n{decoded}"), index))
                })
                .clone()
        };
        let here = load(&system);
        let (combined, index) = (&here.0, &here.1);
        // A game that moves to another system has its gamelist entry moved
        // first: a tag it left in the new list may still name the old picture.
        let there = (new_system != system).then(|| load(&new_system));
        let new_bases = tag_bases(media_root, gamelists, roots, &new_system);
        let bases = tag_bases(media_root, gamelists, roots, &system);
        for file in files {
            let Some(type_folder) = file
                .ancestors()
                .find(|a| a.parent() == Some(&media_root.join(&system)))
            else {
                continue;
            };
            // The same type folder, in the system the game is in now.
            let type_folder = media_root
                .join(&new_system)
                .join(type_folder.file_name().unwrap_or_default());
            let mut name = new_stem.clone();
            if let Some(extension) = file.extension() {
                name.push(".");
                name.push(extension);
            }
            let to = type_folder
                .join(new_inside.parent().unwrap_or(Path::new("")))
                .join(name);
            let why = if !std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_file()) {
                Some("not a regular file, so it was left as it was".to_string())
            } else if let crate::es_de_media_tags::Decision::Refuse(why) =
                crate::es_de_media_tags::decide(index.as_ref(), combined, &bases, &file, &to)
            {
                Some(why)
            } else if let Some(there) = &there
                && let crate::es_de_media_tags::Decision::Refuse(why) =
                    crate::es_de_media_tags::decide(
                        there.1.as_ref(),
                        &there.0,
                        &new_bases,
                        &file,
                        &to,
                    )
            {
                Some(why)
            } else if std::fs::symlink_metadata(&to).is_ok() || taken.contains(&to) {
                Some(format!(
                    "{} already exists and was kept, so this file was left as it was",
                    to.display()
                ))
            } else {
                None
            };
            match why {
                Some(why) => plan.refused.push((file, why)),
                None => {
                    taken.insert(to.clone());
                    plan.identities.push(identity(&file).unwrap_or_default());
                    plan.renames.push((file, to));
                }
            }
        }
    }
    plan
}

/// Makes the planned renames, each without ever replacing a file. Returns
/// what was renamed (`rewritten`, from and to) and what was not.
pub fn apply(plan: &MediaPlan) -> RelinkReport {
    let mut report = RelinkReport {
        skipped: plan.refused.clone(),
        ..RelinkReport::default()
    };
    let listings = crate::metadata_engine::beside_games::BeforeRenames::note(&plan.renames);
    for (at, (from, to)) in plan.renames.iter().enumerate() {
        if let Some(parent) = to.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            report
                .skipped
                .push((from.clone(), format!("not renamed: {error}")));
            continue;
        }
        match rename_noreplace(from, to) {
            Ok(()) => {
                report.items += 1;
                report.rewritten.push((from.clone(), to.clone()));
                report
                    .identities
                    .push(plan.identities.get(at).copied().unwrap_or_default());
            }
            Err(NoClobberError::DestinationExists) => report.skipped.push((
                from.clone(),
                format!(
                    "{} appeared meanwhile and was kept, so this file was left as it was",
                    to.display()
                ),
            )),
            Err(error) => report
                .skipped
                .push((from.clone(), format!("not renamed: {error}"))),
        }
    }
    if let Some(listings) = listings {
        listings.made(&report.rewritten);
    }
    report
}

/// The system a media file belongs to: the first name under `<media>/`.
fn system_of_media(media_root: &Path, file: &Path) -> Option<String> {
    let rest = file.strip_prefix(media_root).ok()?;
    rest.components()
        .next()
        .and_then(|part| part.as_os_str().to_str())
        .map(str::to_string)
}

/// The artwork renames worked out together with the gamelist changes that
/// go with them, nothing written yet.
#[derive(Debug, Clone, Default)]
pub struct TagPrep {
    /// The renames to make (those whose tag cannot be followed are in
    /// `refused`).
    pub plan: MediaPlan,
    /// What to record before the first change.
    pub steps: Vec<crate::es_de_media_tags::TagStep>,
    /// Lines for the outcome message.
    pub notes: Vec<String>,
    systems: Vec<(String, PathBuf, crate::es_de_media_tags::Prepared)>,
}

/// Works out, without writing anything, which of `plan`'s renames can be made
/// together with the ES-DE gamelist tag that names the file: a file whose tag
/// cannot be changed is not renamed, a file no tag names is renamed as
/// before.
pub fn prepare_following_tags(
    plan: &MediaPlan,
    media_root: &Path,
    gamelists: &Path,
    roots: &[PathBuf],
) -> TagPrep {
    use crate::es_de_media_tags::{Decision, TagStep, decide, open_gamelist, prepare_opened};
    let mut prep = TagPrep::default();
    let mut kept: Vec<usize> = Vec::new();
    let mut refused = plan.refused.clone();
    let mut systems: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (at, (from, _)) in plan.renames.iter().enumerate() {
        match system_of_media(media_root, from) {
            Some(system) => systems.entry(system).or_default().push(at),
            None => kept.push(at),
        }
    }
    for (system, indices) in systems {
        let file = gamelists.join(&system).join("gamelist.xml");
        let bases = tag_bases(media_root, gamelists, roots, &system);
        let opened = match open_gamelist(&file) {
            Ok(Some(opened)) => opened,
            Ok(None) => {
                kept.extend(indices);
                continue;
            }
            Err(why) => {
                // Not readable: a picture it might name stays as it is, the
                // others still follow.
                for at in indices {
                    let (from, _) = &plan.renames[at];
                    let name = from
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let named = std::fs::read(&file).ok().is_some_and(|bytes| {
                        let text = String::from_utf8_lossy(&bytes).into_owned();
                        text.contains(&name)
                            || crate::es_de_gamelist_relink::decode(&text)
                                .is_some_and(|decoded| decoded.contains(&name))
                    });
                    if !name.is_empty() && named {
                        refused.push((
                            from.clone(),
                            format!("its ES-DE gamelist tag could not be changed ({why}), so it was left as it was"),
                        ));
                    } else {
                        kept.push(at);
                    }
                }
                continue;
            }
        };
        // Each picture is decided on its own: no tag, one tag that can
        // follow, or left as it is (this also guards an Undo, whose renames
        // were planned from the journal and never saw the gamelist).
        let mut following: Vec<usize> = Vec::new();
        for &at in &indices {
            let (from, to) = &plan.renames[at];
            match decide(opened.index.as_ref(), &opened.combined, &bases, from, to) {
                Decision::NoTag => kept.push(at),
                Decision::Follow => following.push(at),
                Decision::Refuse(why) => refused.push((from.clone(), why)),
            }
        }
        if following.is_empty() {
            continue;
        }
        let pairs: Vec<(PathBuf, PathBuf)> = following
            .iter()
            .map(|&at| plan.renames[at].clone())
            .collect();
        match prepare_opened(opened, &bases, &pairs) {
            Ok(Some(prepared)) => {
                prep.notes.extend(prepared.left.iter().cloned());
                if prepared.changes.is_empty() {
                    kept.extend(following);
                    continue;
                }
                prep.steps.push(TagStep {
                    gamelist: file.clone(),
                    before_sha: prepared.before_sha.clone(),
                    after_sha: prepared.after_sha.clone(),
                    tags: prepared
                        .changes
                        .iter()
                        .map(|(_, old, new)| (old.clone(), new.clone()))
                        .collect(),
                    // Only the pictures a tag names.
                    pictures: prepared
                        .changes
                        .iter()
                        .map(|(position, _, _)| {
                            let at = following[*position];
                            let (from, to) = plan.renames[at].clone();
                            (
                                from,
                                to,
                                plan.identities.get(at).copied().unwrap_or_default(),
                            )
                        })
                        .collect(),
                });
                // A picture decided as following but with no tag changed
                // (its tag text could not be read) is left as it is.
                let changed: BTreeSet<usize> = prepared
                    .changes
                    .iter()
                    .map(|(position, _, _)| *position)
                    .collect();
                for (position, &at) in following.iter().enumerate() {
                    if changed.contains(&position) {
                        kept.push(at);
                    } else {
                        refused.push((
                            plan.renames[at].0.clone(),
                            "its ES-DE gamelist tag could not be changed, so it was left as it was"
                                .into(),
                        ));
                    }
                }
                prep.systems.push((system.clone(), file.clone(), prepared));
            }
            Ok(None) => {
                for at in following {
                    refused.push((
                        plan.renames[at].0.clone(),
                        "its ES-DE gamelist tag could not be changed, so it was left as it was"
                            .into(),
                    ));
                }
            }
            Err(why) => {
                for at in following {
                    refused.push((
                        plan.renames[at].0.clone(),
                        format!("its ES-DE gamelist tag could not be changed ({why}), so it was left as it was"),
                    ));
                }
            }
        }
    }
    kept.sort_unstable();
    prep.plan = MediaPlan {
        renames: kept.iter().map(|&at| plan.renames[at].clone()).collect(),
        identities: kept
            .iter()
            .map(|&at| plan.identities.get(at).copied().unwrap_or_default())
            .collect(),
        refused,
        not_ours: plan.not_ours,
        blocked: plan.blocked.clone(),
    };
    prep
}

/// Makes what [`prepare_following_tags`] worked out: the gamelists first
/// (a backup kept, read again just before each is replaced), then the
/// renames. A tag changed for a file that then could not be renamed is put
/// back. Returns the report and lines for the outcome message.
pub fn execute_following_tags(
    prep: TagPrep,
    media_root: &Path,
    stamp: u64,
) -> (RelinkReport, Vec<String>) {
    use crate::es_de_media_tags::{commit_retag, swap_tags};
    let mut notes = prep.notes;
    let mut written: BTreeSet<String> = BTreeSet::new();
    let mut plan = prep.plan;
    for (system, file, prepared) in &prep.systems {
        match commit_retag(file, prepared, stamp) {
            Ok(_) => {
                notes.push(format!(
                    "{} ES-DE gamelist tag{} changed to follow the artwork (a backup of the gamelist is kept beside it).",
                    prepared.changes.len(),
                    if prepared.changes.len() == 1 { "" } else { "s" }
                ));
                written.insert(system.clone());
            }
            Err(why) => {
                // Not written: its pictures stay as they are.
                let step = prep.steps.iter().find(|step| &step.gamelist == file);
                for (from, to, _) in step.iter().flat_map(|step| step.pictures.iter()) {
                    if let Some(at) = plan.renames.iter().position(|(f, t)| f == from && t == to) {
                        plan.renames.remove(at);
                        if at < plan.identities.len() {
                            plan.identities.remove(at);
                        }
                        plan.refused.push((
                            from.clone(),
                            format!("its ES-DE gamelist tag could not be changed ({why}), so it was left as it was"),
                        ));
                    }
                }
            }
        }
    }
    let report = apply(&plan);
    // A tag changed for a file that then could not be renamed is put back.
    let renamed: BTreeSet<&PathBuf> = report.rewritten.iter().map(|(from, _)| from).collect();
    for (system, file, prepared) in &prep.systems {
        if !written.contains(system) {
            continue;
        }
        let Some(step) = prep.steps.iter().find(|step| &step.gamelist == file) else {
            continue;
        };
        let back: Vec<(String, String)> = step
            .pictures
            .iter()
            .zip(&prepared.changes)
            .filter(|((from, _, _), _)| {
                plan.renames.iter().any(|(f, _)| f == from) && !renamed.contains(from)
            })
            .map(|(_, (_, old, new))| (new.clone(), old.clone()))
            .collect();
        if back.is_empty() {
            continue;
        }
        let put_back = std::fs::read(file)
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                let seal = crate::es_de_gamelist_relink::seal(file)?;
                let text = String::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_string())?;
                match swap_tags(&text, &back)? {
                    Some(new_text) => {
                        crate::es_de_gamelist_relink::replace_checked(file, &seal, &new_text, stamp)
                            .map(|_| ())
                    }
                    None => Err("the tag was not found".to_string()),
                }
            });
        if let Err(why) = put_back {
            notes.push(format!(
                "A file was not renamed, and its ES-DE gamelist tag could not be put back ({why}); the gamelist backup beside it has the earlier text."
            ));
        }
    }
    let _ = media_root;
    (report, notes)
}

/// [`prepare_following_tags`] then [`execute_following_tags`].
pub fn apply_following_tags(
    plan: &MediaPlan,
    media_root: &Path,
    gamelists: &Path,
    roots: &[PathBuf],
    stamp: u64,
) -> (RelinkReport, Vec<String>) {
    execute_following_tags(
        prepare_following_tags(plan, media_root, gamelists, roots),
        media_root,
        stamp,
    )
}

/// One line for an outcome message, or `None` when no artwork was involved.
pub fn summary_line(report: &RelinkReport) -> Option<String> {
    if report.retroarch_running {
        return Some(
            "ES-DE may be open, so its artwork was not renamed: it keeps the previous name. It will be finished the next time EmuWiz starts with ES-DE closed.".into(),
        );
    }
    let mut parts = Vec::new();
    if report.items > 0 {
        parts.push(format!(
            "{} ES-DE artwork file{} renamed to follow the game.",
            report.items,
            if report.items == 1 { "" } else { "s" }
        ));
    }
    if !report.skipped.is_empty() {
        parts.push(format!(
            "{} ES-DE artwork file{} left with the previous name: {}.",
            report.skipped.len(),
            if report.skipped.len() == 1 { "" } else { "s" },
            report
                .skipped
                .iter()
                .map(|(file, why)| format!("{} ({why})", file.display()))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

#[cfg(test)]
#[path = "es_de_media_follow_tests.rs"]
mod tests;
