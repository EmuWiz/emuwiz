//! What became of the pictures and manuals of a rename in which games traded
//! names, worked out from the sealed History alone. Read only: it lists, for a
//! person to approve, which picture is where and where it belongs; it writes
//! nothing and moves nothing.
//!
//! Each game's picture is followed through the renames its steps recorded
//! (the artwork records beside the journals); where it lies now is looked at
//! once, and the name it should have is the game's final file name. A title
//! carried by more than one game file (the same name in two formats) has one
//! picture between them, which cannot follow both: those are listed apart and
//! never planned.

use super::game_rename::rename_group_of;
use super::playlist_follow::{Target, compose_moves, recorded_artwork};
use crate::dat::rename_apply::model::{EntryState, TransactionOperation};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// How well a line is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// A recorded artwork move, or a file at a temporary name that the
    /// journal says a game was parked under.
    Proven,
    /// The position is taken from the file's name alone.
    Inferred,
}

/// What is proposed for one picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Move it to the name it belongs under.
    Move,
    /// A shared picture: copy it to this game's name.
    Copy,
    /// The place already holds a byte-identical file: nothing is made, the
    /// file is kept and recorded as retained.
    Reuse,
    /// The place holds a different file: never overwritten; both are kept
    /// and the person is told.
    Conflict,
    /// A shared original that another game file still carries the stem of.
    Retain,
    /// A shared original once every game file that carried its stem has
    /// moved on, and every copy is made.
    Remove,
    /// A shared original whose name a renamed game's own picture needs.
    /// Proposed only when it is proven to have been there since before the
    /// rename, so it belonged to the games that had that name then, and each
    /// of them gets an identical copy under its new name.
    GiveWay,
    /// A proven stuck picture byte-identical to the one placed at the name
    /// both claim: taken away once that one is there.
    Duplicate,
    /// Its name has a different picture: copied beside it as an alternative.
    AlternativeCopy,
    /// Its name has a different picture: moved beside it as an alternative.
    AlternativeMove,
}

/// Which matches made by file name alone a person has ticked. Matches
/// EmuWiz's records prove are always selected; ambiguous ones never.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approved {
    All,
    /// Those going into these picture folders.
    Folders(BTreeSet<PathBuf>),
    /// As `probable`, and in these picture folders a renamed game's picture
    /// takes a name it shares with a game file that was not renamed.
    Taking {
        probable: Box<Approved>,
        shared: BTreeSet<PathBuf>,
    },
}

impl Approved {
    /// Proven associations only.
    #[must_use]
    pub fn none() -> Self {
        Self::Folders(BTreeSet::new())
    }
}

/// The rule that decides which of two different pictures takes a name.
pub const DEFAULT_PICTURE_RULE: &str = "A picture the rename records show is another game's \
     moves on to that game. A game's own picture at the name stays; where whose it is cannot be \
     told, both are left, and a picture waiting under a temporary name is kept beside the name as \
     an alternative. Between two claims, one EmuWiz's records tie to the game is used before \
     one matched by file name, then the first present file name in the alphabet, and the others \
     are kept beside it.";

/// One proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub action: Action,
    pub from: PathBuf,
    pub to: Option<PathBuf>,
    pub evidence: Evidence,
}

/// The listing.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PictureListing {
    /// Every proposal, with how well it is known.
    pub lines: Vec<Line>,
    /// A picture to move: where it lies now, where it belongs.
    pub moves: Vec<(PathBuf, PathBuf)>,
    /// Of those, the ones whose place is taken by a file no move of the
    /// listing frees.
    pub blocked: Vec<(PathBuf, PathBuf)>,
    /// Pictures already where they belong.
    pub in_place: usize,
    /// Pictures of titles carried by more than one game file: left, for the
    /// person to choose.
    pub shared: Vec<PathBuf>,
    /// Names claimed by several byte-identical pictures: one is placed.
    pub contested_identical: usize,
    /// Names claimed by different pictures: a conflict unless one claim is
    /// proven and the others are not.
    pub contested_different: usize,
    /// Names already holding a different picture that nothing moves away.
    pub occupied: usize,
    /// (the name, the different picture kept beside it as an alternative)
    pub alternatives: Vec<(PathBuf, PathBuf)>,
    /// Moves refused a name, until they are given an alternative one.
    pub(super) refused_moves: BTreeSet<(PathBuf, PathBuf)>,
    /// Probable matches, by file name only, that are not ticked.
    pub probable: Vec<Line>,
    /// Pictures whose name a game file outside the rename also has, and
    /// which a different picture holds.
    pub name_shared: BTreeSet<PathBuf>,
    /// Games for which no picture could be found.
    pub without_picture: usize,
}

fn stem(path: &Path) -> Option<OsString> {
    path.file_stem().map(OsString::from)
}

/// The listing for the one Apply `operation` made (its parent id, or the id
/// of its only group).
#[must_use]
pub fn list_pictures(journal_dir: &Path, operation: &str) -> PictureListing {
    list_pictures_approving(journal_dir, operation, &Approved::All)
}

/// [`list_pictures_approving`] for looking: no file is opened, and files of
/// the same size are taken as the same until a repair checks them.
#[must_use]
pub fn list_pictures_by_size(
    journal_dir: &Path,
    operation: &str,
    approved: &Approved,
) -> PictureListing {
    BY_SIZE.with(|by_size| by_size.set(true));
    let listing = list_pictures_approving(journal_dir, operation, approved);
    BY_SIZE.with(|by_size| by_size.set(false));
    listing
}

/// [`list_pictures`], holding back the file-name matches nobody ticked.
#[must_use]
pub fn list_pictures_approving(
    journal_dir: &Path,
    operation: &str,
    approved: &Approved,
) -> PictureListing {
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    let mut mine: Vec<_> = journals
        .iter()
        .filter_map(|journal| {
            rename_group_of(journal)
                .filter(|group| group.operation() == operation)
                .map(|group| (group.step, journal))
        })
        .collect();
    mine.sort_by_key(|(step, journal)| (*step, journal.created_at_unix));
    let ids: Vec<&str> = mine
        .iter()
        .map(|(_, journal)| journal.transaction_id.as_str())
        .collect();
    let net = compose_moves(mine.iter().map(|(_, journal)| {
        journal
            .entries
            .iter()
            .filter(|entry| entry.state == EntryState::Applied)
            .filter(|entry| matches!(entry.operation, TransactionOperation::RenameMove))
            .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
            .collect::<BTreeMap<_, _>>()
    }));
    let games: Vec<(&PathBuf, &PathBuf)> = net
        .iter()
        .filter(|(from, _)| !super::swap_groups::is_sidecar(from))
        .collect();
    // Titles carried by more than one game file, in a folder: the games of
    // this rename, and the files of the folder it did not touch.
    let mut carried: BTreeMap<(Option<PathBuf>, OsString), BTreeSet<PathBuf>> = BTreeMap::new();
    for (from, _) in &games {
        if let Some(stem) = stem(from) {
            carried
                .entry((from.parent().map(Path::to_path_buf), stem))
                .or_default()
                .insert((*from).clone());
        }
    }
    let folders: BTreeSet<PathBuf> = games
        .iter()
        .filter_map(|(from, _)| from.parent().map(Path::to_path_buf))
        .collect();
    let finals: BTreeSet<&PathBuf> = net.values().collect();
    let mut unrenamed: BTreeSet<(PathBuf, OsString)> = BTreeSet::new();
    let mut shared_wants: BTreeSet<PathBuf> = BTreeSet::new();
    for folder in &folders {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if net.contains_key(&path)
                || finals.contains(&path)
                || super::swap_groups::is_sidecar(&path)
                || !entry.file_type().is_ok_and(|kind| kind.is_file())
            {
                continue;
            }
            if let Some(stem) = stem(&path) {
                unrenamed.insert((folder.clone(), stem));
            }
            if let Some(stem) = stem(&path)
                && let Some(files) = carried.get_mut(&(Some(folder.clone()), stem))
            {
                files.insert(path);
            }
        }
    }
    // When the rename began: a file written before then, and never put there
    // by the rename itself, is what had that name then.
    let began = mine
        .iter()
        .map(|(_, journal)| journal.created_at_unix)
        .min()
        .unwrap_or(0);
    // Where each picture has been, from the records, oldest first.
    let mut recorded: Vec<(PathBuf, PathBuf, (u64, u64, u64))> =
        recorded_artwork(Target::RomMedia, journal_dir, &ids);
    recorded.reverse();
    let mut used = vec![false; recorded.len()];
    let mut by_was: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
    for (number, (was, _, _)) in recorded.iter().enumerate() {
        by_was.entry(was.clone()).or_default().push(number);
    }
    // The stems games carry when the rename is over (renamed or not).
    let carried_after: BTreeSet<(Option<PathBuf>, OsString)> = games
        .iter()
        .filter_map(|(_, to)| stem(to).map(|s| (to.parent().map(Path::to_path_buf), s)))
        .chain(carried.iter().flat_map(|((folder, stem), files)| {
            files
                .iter()
                .filter(|file| !net.contains_key(*file))
                .map(|_| (folder.clone(), stem.clone()))
                .collect::<Vec<_>>()
        }))
        .collect();
    let named = |media: &Path, stem: &OsString, kind: Option<&std::ffi::OsStr>| {
        let mut name = stem.clone();
        if let Some(kind) = kind {
            name.push(".");
            name.push(kind);
        }
        media.join(name)
    };
    let mut out = PictureListing::default();
    let mut done: BTreeSet<PathBuf> = BTreeSet::new();
    let repaired = super::picture_repair::placed(journal_dir, operation);
    // Shared originals only the renamed games had, every copy of them made.
    let mut given_up: BTreeSet<PathBuf> = BTreeSet::new();
    // Each folder is listed once and its pictures indexed by name; the games
    // by folder and name. A game then finds its pictures and its namesakes
    // by a lookup, not by a walk over the folder or over every game.
    let mut media_of: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    let mut listed: BTreeMap<PathBuf, BTreeMap<String, Vec<PathBuf>>> = BTreeMap::new();
    let mut owners_of: BTreeMap<(PathBuf, OsString), Vec<&(&PathBuf, &PathBuf)>> = BTreeMap::new();
    for game in &games {
        if let (Some(folder), Some(old)) = (game.0.parent(), stem(game.0)) {
            owners_of
                .entry((folder.to_path_buf(), old))
                .or_default()
                .push(game);
        }
    }
    for (from, _) in &games {
        let (Some(old_stem), Some(folder)) = (stem(from), from.parent()) else {
            continue;
        };
        let parked = format!("{} (swapping", old_stem.to_string_lossy());
        for base in [Some(folder), folder.parent()].into_iter().flatten() {
            let medias = media_of
                .entry(base.to_path_buf())
                .or_insert_with(|| crate::rom_folder_media::media_folders(base))
                .clone();
            for media in medias {
                let index = listed.entry(media.clone()).or_insert_with(|| {
                    let mut index: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
                    for entry in std::fs::read_dir(&media).into_iter().flatten().flatten() {
                        let at = entry.path();
                        if let Some(at_stem) = stem(&at) {
                            index
                                .entry(at_stem.to_string_lossy().into_owned())
                                .or_default()
                                .push(at);
                        }
                    }
                    index
                });
                let old_key = old_stem.to_string_lossy().into_owned();
                let mut found: Vec<PathBuf> = index.get(&old_key).cloned().unwrap_or_default();
                found.extend(
                    index
                        .range(parked.clone()..)
                        .take_while(|(name, _)| name.starts_with(&parked))
                        .flat_map(|(_, files)| files.iter().cloned()),
                );
                for at in found {
                    let Some(at_stem) = stem(&at) else {
                        continue;
                    };
                    let at_temporary = at_stem.to_string_lossy().starts_with(&parked);
                    if at_stem != old_stem && !at_temporary {
                        continue;
                    }
                    if !done.insert(at.clone()) {
                        continue;
                    }
                    if repaired.contains(&at) {
                        out.in_place += 1;
                        continue;
                    }
                    let owners: Vec<&(&PathBuf, &PathBuf)> = owners_of
                        .get(&(folder.to_path_buf(), old_stem.clone()))
                        .cloned()
                        .unwrap_or_default();
                    let outsiders = carried
                        .get(&(Some(folder.to_path_buf()), old_stem.clone()))
                        .map_or(0, |files| {
                            files.iter().filter(|f| !net.contains_key(*f)).count()
                        });
                    let kind = at.extension();
                    if owners.len() + outsiders > 1 {
                        // One picture, several game files: copied to each
                        // game's new name, never over a different file; the
                        // original goes only when nothing carries its stem.
                        let mut every_place_made = true;
                        // A parked picture also goes back to the name a game
                        // outside the rename still has.
                        let stays = (at_temporary && outsiders > 0).then(|| old_stem.clone());
                        for new_stem in owners.iter().filter_map(|(_, to)| stem(to)).chain(stays) {
                            let want = named(&media, &new_stem, kind);
                            if want == at {
                                continue;
                            }
                            if unrenamed.contains(&(folder.to_path_buf(), new_stem.clone())) {
                                shared_wants.insert(want.clone());
                            }
                            let action = if std::fs::symlink_metadata(&want).is_err() {
                                Action::Copy
                            } else if same_bytes(&at, &want) {
                                Action::Reuse
                            } else {
                                every_place_made = false;
                                Action::Conflict
                            };
                            out.lines.push(Line {
                                action,
                                from: at.clone(),
                                to: Some(want),
                                // A parked picture's record says which
                                // name it was parked from.
                                evidence: if at_temporary {
                                    Evidence::Proven
                                } else {
                                    Evidence::Inferred
                                },
                            });
                        }
                        out.shared.push(at.clone());
                        if outsiders == 0
                            && every_place_made
                            && !at_temporary
                            && !recorded.iter().any(|(_, to, _)| to == &at)
                            && written_before(&at, began)
                        {
                            given_up.insert(at.clone());
                        }
                        let still_carried = outsiders > 0
                            || carried_after
                                .contains(&(Some(folder.to_path_buf()), old_stem.clone()));
                        out.lines.push(Line {
                            action: if still_carried || !every_place_made || at_temporary {
                                Action::Retain
                            } else {
                                Action::Remove
                            },
                            from: at,
                            to: None,
                            evidence: Evidence::Inferred,
                        });
                        continue;
                    }
                    let Some((_, to)) = owners.first() else {
                        continue;
                    };
                    let Some(new_stem) = stem(to) else {
                        continue;
                    };
                    let mut now = at.clone();
                    let mut proven = at_temporary;
                    // Follow the records in order: each moves it on from where it
                    // was to where it went, and a record serves one picture.
                    let mut cursor = 0;
                    while let Some(number) = by_was
                        .get(&now)
                        .and_then(|at| at.iter().copied().find(|n| *n >= cursor && !used[*n]))
                    {
                        used[number] = true;
                        now = recorded[number].1.clone();
                        proven = true;
                        cursor = number + 1;
                    }
                    let want = named(&media, &new_stem, kind);
                    if unrenamed.contains(&(folder.to_path_buf(), new_stem.clone())) {
                        shared_wants.insert(want.clone());
                    }
                    if now == want {
                        out.in_place += 1;
                    } else if std::fs::symlink_metadata(&now).is_ok() {
                        out.lines.push(Line {
                            action: Action::Move,
                            from: now.clone(),
                            to: Some(want.clone()),
                            evidence: if proven {
                                Evidence::Proven
                            } else {
                                Evidence::Inferred
                            },
                        });
                        out.moves.push((now, want));
                    } else {
                        out.without_picture += 1;
                    }
                }
            }
        }
    }
    one_claim_each(&mut out);
    // What a follow record wrote is that game's own picture.
    let own: BTreeSet<PathBuf> = recorded.iter().map(|(_, to, _)| to.clone()).collect();
    let displaced = displace(&mut out, &own, |at| written_before(at, began));
    hold_probable(&mut out, &mut given_up, approved);
    // A renamed game may now carry that stem and bring its own picture: the
    // shared original, copied for all who had it, makes way for it.
    for line in &mut out.lines {
        if line.action == Action::Retain
            && given_up.contains(&line.from)
            && out.moves.iter().any(|(_, to)| to == &line.from)
        {
            line.action = Action::GiveWay;
            line.evidence = Evidence::Proven;
        }
    }
    let freed: BTreeSet<PathBuf> = out
        .moves
        .iter()
        .map(|(from, _)| from)
        .chain(
            out.lines
                .iter()
                .filter(|line| line.action == Action::GiveWay)
                .map(|line| &line.from),
        )
        .cloned()
        .collect();
    let (blocked, _): (Vec<_>, Vec<_>) = out
        .moves
        .iter()
        .cloned()
        .partition(|(_, to)| std::fs::symlink_metadata(to).is_ok() && !freed.contains(to));
    // A move whose place stays taken is a conflict, with both files named.
    for line in &mut out.lines {
        if line.action == Action::Move
            && blocked
                .iter()
                .any(|(from, to)| from == &line.from && line.to.as_ref() == Some(to))
        {
            line.action = Action::Conflict;
            out.refused_moves
                .extend(blocked.iter().filter(|b| b.0 == line.from).cloned());
        }
    }
    out.moves.retain(|one| !blocked.contains(one));
    // A name whose present picture is going is free: only the claimants for
    // it are in question.
    let leaving: BTreeSet<PathBuf> = out
        .moves
        .iter()
        .map(|(from, _)| from.clone())
        .chain(
            out.lines
                .iter()
                .filter(|line| line.action == Action::GiveWay)
                .map(|line| line.from.clone()),
        )
        .collect();
    let left_alone = share_names(&mut out, &shared_wants, &leaving, approved);
    leave_alone(&mut out, &left_alone);
    let settled: BTreeSet<PathBuf> = own
        .union(&leaving)
        .chain(&shared_wants)
        .chain(&left_alone)
        .cloned()
        .collect();
    keep_both(&mut out, &settled, &displaced);
    retire_parked(&mut out);
    let carried_names: BTreeSet<OsString> =
        carried_after.iter().map(|(_, name)| name.clone()).collect();
    keep_needed(&mut out, &carried_names);
    out
}

/// A picture whose content is already where its game wants it is redundant
/// only when no game needs it where it is. One at the name of a game file
/// that is there when the rename is over stays, unless another picture is on
/// its way to that name: taking it to recovery storage would leave that game
/// without a picture.
fn keep_needed(out: &mut PictureListing, carried: &BTreeSet<OsString>) {
    let arriving: BTreeSet<PathBuf> = out.moves.iter().map(|(_, to)| to.clone()).collect();
    for line in &mut out.lines {
        if line.action == Action::Duplicate
            && !parked(&line.from)
            && !arriving.contains(&line.from)
            && stem(&line.from).is_some_and(|name| carried.contains(&name))
        {
            line.action = Action::Reuse;
        }
    }
}

/// A name a renamed game shares with a game file that was not renamed can
/// show one picture only. The one there stays, unless the person chose for
/// its folder that the renamed game's picture takes the name and the one
/// there is kept beside it. The renamed game's picture is otherwise left
/// exactly where it is when it has a name of its own, and kept beside the
/// name as an alternative (see [`keep_both`]) when it waits under a temporary
/// one. Returns the pictures left where they are.
fn share_names(
    out: &mut PictureListing,
    shared_wants: &BTreeSet<PathBuf>,
    leaving: &BTreeSet<PathBuf>,
    approved: &Approved,
) -> BTreeSet<PathBuf> {
    let mut held: Vec<(usize, PathBuf, PathBuf)> = Vec::new();
    for (number, line) in out.lines.iter().enumerate() {
        let (Action::Conflict, Some(to), Evidence::Proven) = (line.action, &line.to, line.evidence)
        else {
            continue;
        };
        if shared_wants.contains(to)
            && !leaving.contains(to)
            && std::fs::symlink_metadata(to).is_ok()
        {
            held.push((number, line.from.clone(), to.clone()));
        }
    }
    let Approved::Taking { shared, .. } = approved else {
        out.name_shared = held.into_iter().map(|(_, from, _)| from).collect();
        return (out.name_shared.iter())
            .filter(|from| !parked(from))
            .cloned()
            .collect();
    };
    let mut taken = BTreeSet::new();
    let mut moving = BTreeSet::new();
    for (number, from, to) in held {
        out.name_shared.insert(from.clone());
        // Only a move can follow the other picture out of the way.
        if !to.parent().is_some_and(|folder| shared.contains(folder))
            || !out.refused_moves.contains(&(from.clone(), to.clone()))
            || taken.contains(&to)
        {
            continue;
        }
        let Some(beside) = (1..100).find_map(|number| {
            alternative(&to, number).filter(|at| std::fs::symlink_metadata(at).is_err())
        }) else {
            continue;
        };
        taken.insert(to.clone());
        moving.insert(from.clone());
        out.lines[number].action = Action::Move;
        let aside = Line {
            action: Action::AlternativeMove,
            from: to.clone(),
            to: Some(beside.clone()),
            evidence: Evidence::Proven,
        };
        match out
            .lines
            .iter()
            .position(|line| line.action == Action::Retain && line.from == to)
        {
            Some(kept) => out.lines[kept] = aside,
            None => out.lines.push(aside),
        }
        out.moves.push((to.clone(), beside.clone()));
        out.moves.push((from, to.clone()));
        out.alternatives.push((to, beside));
    }
    (out.name_shared.difference(&moving))
        .filter(|from| !parked(from))
        .cloned()
        .collect()
}

/// Takes every step of the pictures in `left` out of the plan: each gets one
/// row saying it stays. A move into the name one of them holds is refused the
/// name, so that its picture is kept beside it instead.
fn leave_alone(out: &mut PictureListing, left: &BTreeSet<PathBuf>) {
    let mut wanted: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    out.lines.retain(|line| {
        let stays = left.contains(&line.from);
        if stays
            && line.action == Action::Conflict
            && let Some(to) = &line.to
        {
            wanted
                .entry(line.from.clone())
                .or_insert_with(|| to.clone());
        }
        !stays
    });
    out.moves
        .retain(|(from, to)| !left.contains(from) && !left.contains(to));
    out.refused_moves.retain(|(from, _)| !left.contains(from));
    for line in &mut out.lines {
        if line.action == Action::Move
            && let Some(to) = &line.to
            && left.contains(to)
        {
            line.action = Action::Conflict;
            out.refused_moves.insert((line.from.clone(), to.clone()));
        }
    }
    for from in left {
        out.lines.push(Line {
            action: Action::Retain,
            from: from.clone(),
            to: wanted.remove(from),
            evidence: Evidence::Proven,
        });
    }
}

/// The `number`th alternative name beside `to`.
fn alternative(to: &Path, number: u32) -> Option<PathBuf> {
    let mut name = stem(to)?;
    name.push(match number {
        1 => " (alternative)".to_string(),
        n => format!(" (alternative {n})"),
    });
    name.push(".");
    name.push(to.extension()?);
    Some(to.with_file_name(name))
}

/// Whether `path` is a name a game was parked under while names were traded.
fn parked(path: &Path) -> bool {
    stem(path).is_some_and(|stem| stem.to_string_lossy().contains(" (swapping"))
}

/// A shared picture under a temporary name belongs to no game by that name:
/// once every place it is wanted has its own copy, the original goes into
/// quarantine instead of staying parked for ever.
fn retire_parked(out: &mut PictureListing) {
    let mut served: BTreeMap<PathBuf, bool> = BTreeMap::new();
    for line in &out.lines {
        if line.action == Action::Retain {
            continue;
        }
        let copied = matches!(
            line.action,
            Action::Copy | Action::AlternativeCopy | Action::Reuse
        );
        *served.entry(line.from.clone()).or_insert(true) &= copied;
    }
    for line in &mut out.lines {
        if line.action == Action::Retain
            && parked(&line.from)
            && served.get(&line.from) == Some(&true)
        {
            line.action = Action::GiveWay;
            line.evidence = Evidence::Proven;
        }
    }
}

/// A picture holding a name that a proven one belongs at, when the journals
/// show whose it is: it sat under the former name of another renamed game
/// since before the rename and nothing put it there. Its own way to that
/// game is then proven too, and so on along the chain.
fn displace(
    out: &mut PictureListing,
    own: &BTreeSet<PathBuf>,
    older: impl Fn(&Path) -> bool,
) -> BTreeSet<PathBuf> {
    let mut displaced = BTreeSet::new();
    loop {
        let wanted: BTreeSet<PathBuf> = out
            .lines
            .iter()
            .filter(|line| line.evidence == Evidence::Proven)
            .filter(|line| matches!(line.action, Action::Move | Action::Copy | Action::Conflict))
            .filter_map(|line| line.to.clone())
            .collect();
        let mut found = false;
        for line in &mut out.lines {
            if line.evidence == Evidence::Inferred
                && matches!(line.action, Action::Move | Action::Copy)
                && wanted.contains(&line.from)
                && !own.contains(&line.from)
                && older(&line.from)
            {
                line.evidence = Evidence::Proven;
                displaced.insert(line.from.clone());
                found = true;
            }
        }
        if !found {
            return displaced;
        }
    }
}

/// Takes the unticked file-name matches out of what will be done. One whose
/// name holds a different picture is not probable but ambiguous.
fn hold_probable(out: &mut PictureListing, given_up: &mut BTreeSet<PathBuf>, approved: &Approved) {
    let approved = match approved {
        Approved::Taking { probable, .. } => probable.as_ref(),
        other => other,
    };
    let Approved::Folders(ticked) = approved else {
        return;
    };
    let leaving: BTreeSet<PathBuf> = out
        .moves
        .iter()
        .map(|(from, _)| from.clone())
        .chain(given_up.iter().cloned())
        .collect();
    let mut dropped = BTreeSet::new();
    let mut kept = Vec::new();
    for mut line in std::mem::take(&mut out.lines) {
        let guess = line.evidence == Evidence::Inferred
            && matches!(line.action, Action::Move | Action::Copy);
        let Some(to) = line.to.clone().filter(|_| guess) else {
            kept.push(line);
            continue;
        };
        let occupied = std::fs::symlink_metadata(&to).is_ok()
            && !leaving.contains(&to)
            && !same_bytes(&line.from, &to);
        let unticked = !to.parent().is_some_and(|folder| ticked.contains(folder));
        if occupied || unticked {
            dropped.insert((line.from.clone(), to));
            // Not every game has its copy: the original keeps its name.
            given_up.remove(&line.from);
        }
        if occupied {
            line.action = Action::Conflict;
            kept.push(line);
        } else if unticked {
            out.probable.push(line);
        } else {
            kept.push(line);
        }
    }
    out.lines = kept;
    out.moves.retain(|one| !dropped.contains(one));
}

/// Every picture refused its name is kept beside it under an alternative one:
/// the same bytes are never kept twice, and nothing is overwritten.
fn keep_both(out: &mut PictureListing, own: &BTreeSet<PathBuf>, displaced: &BTreeSet<PathBuf>) {
    let mut planned: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let mut occupied = BTreeSet::new();
    for line in &mut out.lines {
        let (Action::Conflict, Some(to)) = (line.action, line.to.clone()) else {
            continue;
        };
        // A guess with no free name is ambiguous: it stays untouched.
        if line.evidence == Evidence::Inferred {
            continue;
        }
        let moving = out.refused_moves.contains(&(line.from.clone(), to.clone()));
        if std::fs::symlink_metadata(&to).is_ok() {
            occupied.insert(to.clone());
            // Whose the picture there is, is not established: both stay as
            // they are. A picture that must leave another game's name is
            // still moved out of the way, and one under a temporary name is
            // no game's by that name: it never stays parked.
            if !own.contains(&to) && !displaced.contains(&line.from) && !parked(&line.from) {
                continue;
            }
        }
        for number in 1..100 {
            let Some(beside) = alternative(&to, number) else {
                break;
            };
            let there = std::fs::symlink_metadata(&beside).is_ok();
            let holder = planned.get(&beside).or(there.then_some(&beside));
            let held = match holder {
                Some(held) if !same_bytes(held, &line.from) => continue,
                held => held.is_some(),
            };
            line.action = match (moving, held) {
                (false, false) => Action::AlternativeCopy,
                (false, true) => Action::Reuse,
                (true, false) => Action::AlternativeMove,
                (true, true) => Action::Duplicate,
            };
            if !held {
                planned.insert(beside.clone(), line.from.clone());
                out.alternatives.push((to.clone(), beside.clone()));
                if moving {
                    out.moves.push((line.from.clone(), beside.clone()));
                }
            }
            line.to = Some(beside);
            break;
        }
    }
    out.occupied = occupied.len();
}

/// One picture is found once, however many ways it is reached, and a name has
/// one picture: see [`DEFAULT_PICTURE_RULE`]. Identical claimants are one
/// picture; different ones are all kept.
fn one_claim_each(out: &mut PictureListing) {
    let claiming = |action| matches!(action, Action::Move | Action::Copy);
    let mut seen = BTreeSet::new();
    out.lines.retain(|line| {
        !claiming(line.action)
            || seen.insert((
                line.action == Action::Move,
                line.from.clone(),
                line.to.clone(),
            ))
    });
    // (from, proven, is a move)
    let mut claims: BTreeMap<PathBuf, Vec<(PathBuf, bool, bool)>> = BTreeMap::new();
    for line in &out.lines {
        if let (true, Some(to)) = (claiming(line.action), &line.to) {
            claims.entry(to.clone()).or_default().push((
                line.from.clone(),
                line.evidence == Evidence::Proven,
                line.action == Action::Move,
            ));
        }
    }
    let mut winners = BTreeMap::new();
    for (to, all) in claims.iter().filter(|(_, all)| all.len() > 1) {
        let identical = all[1..]
            .iter()
            .all(|(from, ..)| same_bytes(&all[0].0, from));
        if identical {
            out.contested_identical += 1;
        } else {
            out.contested_different += 1;
        }
        // For identical ones a move first: it clears the file it comes from.
        let first = all
            .iter()
            .min_by_key(|(from, proven, moves)| {
                (!proven, identical && !moves, from.file_name(), from)
            })
            .unwrap_or(&all[0]);
        let ambiguous = !identical && !all.iter().any(|(_, proven, _)| *proven);
        let winner = (!ambiguous).then(|| first.0.clone());
        winners.insert(to.clone(), (winner, first.2));
    }
    let mut refused = BTreeSet::new();
    for line in &mut out.lines {
        let (true, Some(to)) = (claiming(line.action), &line.to) else {
            continue;
        };
        let moving = line.action == Action::Move;
        let Some((winner, winner_moves)) = winners.get(to) else {
            continue;
        };
        if winner.as_ref() == Some(&line.from) && *winner_moves == moving {
            continue;
        }
        let pair = (line.from.clone(), to.clone());
        line.action = if !winner
            .as_ref()
            .is_some_and(|winner| same_bytes(winner, &line.from))
        {
            Action::Conflict
        } else if line.evidence == Evidence::Proven && moving {
            Action::Duplicate
        } else {
            Action::Reuse
        };
        if moving {
            refused.insert(pair);
        }
    }
    let mut kept = BTreeSet::new();
    out.moves
        .retain(|one| !refused.contains(one) && kept.insert(one.clone()));
    for line in &out.lines {
        if line.action == Action::Conflict
            && let Some(to) = &line.to
            && refused.contains(&(line.from.clone(), to.clone()))
        {
            out.refused_moves.insert((line.from.clone(), to.clone()));
        }
    }
}

/// Whether the file at `path` was last written before `unix_seconds`.
fn written_before(path: &Path, unix_seconds: u64) -> bool {
    std::fs::symlink_metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .is_some_and(|since| since.as_secs() < unix_seconds)
}

thread_local! {
    static BY_SIZE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

type Seen = (PathBuf, u64, Option<std::time::SystemTime>);

thread_local! {
    static DIGESTS: std::cell::RefCell<std::collections::HashMap<Seen, String>> =
        std::cell::RefCell::default();
    static BYTES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The bytes of picture and manual content this thread has read.
#[must_use]
pub fn bytes_read() -> u64 {
    BYTES_READ.with(std::cell::Cell::get)
}

/// The checksum of a file, read once while its size and time stay the same.
/// For looking only: a change to a file is always preceded by a fresh read.
pub(super) fn digest_of(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let meta = std::fs::metadata(path).ok()?;
    let key = (path.to_path_buf(), meta.len(), meta.modified().ok());
    if let Some(found) = DIGESTS.with(|seen| seen.borrow().get(&key).cloned()) {
        return Some(found);
    }
    let bytes = std::fs::read(path).ok()?;
    BYTES_READ.with(|read| read.set(read.get() + bytes.len() as u64));
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    DIGESTS.with(|seen| seen.borrow_mut().insert(key, digest.clone()));
    Some(digest)
}

/// Whether two files hold the same bytes (read only). Different sizes settle
/// it without reading either; when only looking, equal sizes do too.
fn same_bytes(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) if x.len() == y.len() => {
            BY_SIZE.with(std::cell::Cell::get)
                || digest_of(a).is_some_and(|one| digest_of(b) == Some(one))
        }
        _ => false,
    }
}

#[cfg(test)]
mod claim_tests {
    use super::*;

    fn claim(out: &mut PictureListing, from: &str, to: &str, evidence: Evidence) {
        out.lines.push(Line {
            action: Action::Move,
            from: from.into(),
            to: Some(to.into()),
            evidence,
        });
        out.moves.push((from.into(), to.into()));
    }

    #[test]
    fn a_name_has_one_picture_and_the_choice_does_not_depend_on_order() {
        let mut out = PictureListing::default();
        claim(&mut out, "a", "x", Evidence::Proven);
        claim(&mut out, "a", "x", Evidence::Proven);
        claim(&mut out, "b", "x", Evidence::Inferred);
        claim(&mut out, "d", "y", Evidence::Proven);
        claim(&mut out, "c", "y", Evidence::Proven);
        one_claim_each(&mut out);
        out.moves.sort();
        assert_eq!(
            out.moves,
            [("a", "x"), ("c", "y")].map(|(a, b)| (PathBuf::from(a), PathBuf::from(b)))
        );
        let conflicts = out
            .lines
            .iter()
            .filter(|line| line.action == Action::Conflict)
            .count();
        assert_eq!((out.lines.len(), conflicts), (4, 2));
    }

    #[test]
    fn identical_claimants_are_one_picture_and_not_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        for name in ["a", "b"] {
            std::fs::write(dir.path().join(name), "same").unwrap();
        }
        let mut out = PictureListing::default();
        claim(&mut out, &path("a"), &path("x"), Evidence::Proven);
        claim(&mut out, &path("b"), &path("x"), Evidence::Proven);
        one_claim_each(&mut out);
        assert_eq!((out.contested_identical, out.contested_different), (1, 0));
        assert_eq!(out.moves.len(), 1);
        assert_eq!(out.lines[1].action, Action::Duplicate);
    }

    #[test]
    fn a_different_picture_is_kept_beside_the_one_at_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        for (name, text) in [("x.png", "there"), ("a.png", "moving"), ("b.png", "moving")] {
            std::fs::write(path(name), text).unwrap();
        }
        let mut out = PictureListing::default();
        for from in ["a.png", "b.png"] {
            out.lines.push(Line {
                action: Action::Conflict,
                from: path(from),
                to: Some(path("x.png")),
                evidence: Evidence::Proven,
            });
            out.refused_moves.insert((path(from), path("x.png")));
        }
        keep_both(&mut out, &[path("x.png")].into(), &BTreeSet::new());
        let beside = path("x (alternative).png");
        assert_eq!(out.occupied, 1);
        assert_eq!(out.alternatives, [(path("x.png"), beside.clone())]);
        assert_eq!(out.moves, [(path("a.png"), beside)]);
        assert_eq!(out.lines[0].action, Action::AlternativeMove);
        assert_eq!(out.lines[1].action, Action::Duplicate);

        // Where nobody knows whose the picture at the name is, both stay.
        out.lines[0] = Line {
            action: Action::Conflict,
            from: path("a.png"),
            to: Some(path("x.png")),
            evidence: Evidence::Proven,
        };
        keep_both(&mut out, &BTreeSet::new(), &BTreeSet::new());
        assert_eq!(out.lines[0].action, Action::Conflict);
    }
}

#[cfg(test)]
mod approval_tests {
    use super::*;

    #[test]
    fn a_guess_is_done_only_when_its_folder_is_ticked_and_proof_always_is() {
        let listing = || {
            let mut out = PictureListing::default();
            for (from, to, evidence) in [
                ("/s/covers/a", "/s/covers/x", Evidence::Inferred),
                ("/s/covers/b", "/s/covers/y", Evidence::Proven),
            ] {
                out.lines.push(Line {
                    action: Action::Move,
                    from: from.into(),
                    to: Some(to.into()),
                    evidence,
                });
                out.moves.push((from.into(), to.into()));
            }
            out
        };
        let mut out = listing();
        let mut given_up = BTreeSet::new();
        hold_probable(&mut out, &mut given_up, &Approved::none());
        assert_eq!(
            (out.moves.len(), out.lines.len(), out.probable.len()),
            (1, 1, 1)
        );
        let mut out = listing();
        let ticked = Approved::Folders([PathBuf::from("/s/covers")].into());
        hold_probable(&mut out, &mut given_up, &ticked);
        assert_eq!((out.moves.len(), out.probable.len()), (2, 0));
    }
}

#[cfg(test)]
mod displace_tests {
    use super::*;

    #[test]
    fn another_games_picture_at_a_proven_name_gets_its_own_proven_way_on() {
        let mut out = PictureListing::default();
        for (from, to, evidence) in [
            ("parked", "one", Evidence::Proven),
            ("one", "two", Evidence::Inferred),
            ("two", "three", Evidence::Inferred),
            ("elsewhere", "four", Evidence::Inferred),
        ] {
            out.lines.push(Line {
                action: Action::Move,
                from: from.into(),
                to: Some(to.into()),
                evidence,
            });
        }
        let displaced = displace(&mut out, &BTreeSet::new(), |_| true);
        assert_eq!(displaced, ["one", "two"].map(PathBuf::from).into());
        assert_eq!(out.lines[3].evidence, Evidence::Inferred);
        out.lines[1].evidence = Evidence::Inferred;
        let own = [PathBuf::from("one")].into();
        assert!(
            displace(&mut out, &own, |_| true)
                .iter()
                .all(|at| at != Path::new("one"))
        );
    }
}

#[cfg(test)]
mod shared_name_tests {
    use super::*;

    #[test]
    fn a_shared_name_keeps_its_picture_unless_its_folder_is_ticked() {
        let temp = tempfile::tempdir().expect("temp");
        let (stranded, held) = (temp.path().join("s.png"), temp.path().join("a.png"));
        std::fs::write(&stranded, "one!").expect("write");
        std::fs::write(&held, "two!").expect("write");
        let mut out = PictureListing::default();
        out.lines.push(Line {
            action: Action::Conflict,
            from: stranded.clone(),
            to: Some(held.clone()),
            evidence: Evidence::Proven,
        });
        out.refused_moves.insert((stranded.clone(), held.clone()));
        let wants = [held.clone()].into();

        let mut left = out.clone();
        let alone = share_names(&mut left, &wants, &BTreeSet::new(), &Approved::none());
        assert_eq!(left.name_shared, [stranded.clone()].into());
        leave_alone(&mut left, &alone);
        keep_both(&mut left, &wants, &BTreeSet::new());
        assert_eq!(left.lines.len(), 1);
        assert_eq!(left.lines[0].action, Action::Retain);
        assert!(left.moves.is_empty());

        let taking = Approved::Taking {
            probable: Box::new(Approved::none()),
            shared: [temp.path().to_path_buf()].into(),
        };
        share_names(&mut out, &wants, &BTreeSet::new(), &taking);
        let beside = temp.path().join("a (alternative).png");
        assert_eq!(out.moves, [(held.clone(), beside), (stranded, held)]);
    }

    /// Three games that passed their names round share one picture's
    /// content. The copy at a name a game still carries is not redundant:
    /// it stays. One at a name no game carries, and one under a temporary
    /// name, still go to recovery storage.
    #[test]
    fn a_redundant_picture_stays_at_the_name_of_a_game_that_is_there() {
        let at = |name: &str| PathBuf::from("/pictures").join(name);
        let mut out = PictureListing::default();
        for from in [
            "A [a2].png",
            "A [a9].png",
            "A [a3] (swapping).png",
            "A [a4].png",
        ] {
            out.lines.push(Line {
                action: Action::Duplicate,
                from: at(from),
                to: Some(at("A [a] (alternative).png")),
                evidence: Evidence::Proven,
            });
        }
        // Another picture is on its way to the last one's name.
        out.moves.push((at("A [a5].png"), at("A [a4].png")));
        let carried: BTreeSet<OsString> = ["A [a2]", "A [a3] (swapping)", "A [a4]"]
            .into_iter()
            .map(OsString::from)
            .collect();
        keep_needed(&mut out, &carried);
        let actions: Vec<Action> = out.lines.iter().map(|line| line.action).collect();
        assert_eq!(
            actions,
            [
                Action::Reuse,
                Action::Duplicate,
                Action::Duplicate,
                Action::Duplicate
            ]
        );
    }

    /// A picture parked under a temporary name does not stay parked when its
    /// name holds a different picture, whether a game that was not renamed
    /// shares that name or nobody can say whose the picture there is: it is
    /// kept beside the name, and the one there is not touched. One at an
    /// ordinary name stays as it is.
    #[test]
    fn a_parked_picture_never_stays_under_its_temporary_name() {
        let temp = tempfile::tempdir().expect("temp");
        let at = |name: &str| temp.path().join(name);
        for (name, text) in [
            ("A [a2] (swapping).png", "parked"),
            ("A [a].png", "there"),
            ("B [a2].png", "ordinary"),
            ("B [a].png", "there"),
            ("C [a2] (swapping).png", "parked"),
            ("C [a].png", "shared"),
        ] {
            std::fs::write(at(name), text).expect("write");
        }
        let mut out = PictureListing::default();
        for (from, to) in [
            ("A [a2] (swapping).png", "A [a].png"),
            ("B [a2].png", "B [a].png"),
            ("C [a2] (swapping).png", "C [a].png"),
        ] {
            out.lines.push(Line {
                action: Action::Conflict,
                from: at(from),
                to: Some(at(to)),
                evidence: Evidence::Proven,
            });
            out.refused_moves.insert((at(from), at(to)));
        }
        let wants: BTreeSet<PathBuf> = [at("C [a].png")].into();
        let alone = share_names(&mut out, &wants, &BTreeSet::new(), &Approved::none());
        assert!(alone.is_empty(), "{alone:?}");
        assert_eq!(out.name_shared, [at("C [a2] (swapping).png")].into());
        leave_alone(&mut out, &alone);
        keep_both(&mut out, &wants, &BTreeSet::new());
        let actions: Vec<Action> = out.lines.iter().map(|line| line.action).collect();
        assert_eq!(
            actions,
            [
                Action::AlternativeMove,
                Action::Conflict,
                Action::AlternativeMove
            ]
        );
        assert_eq!(
            out.moves,
            [
                (at("A [a2] (swapping).png"), at("A [a] (alternative).png")),
                (at("C [a2] (swapping).png"), at("C [a] (alternative).png")),
            ]
        );
        assert_eq!(out.lines[1].to, Some(at("B [a].png")));
        assert_eq!(out.alternatives.len(), 2);
        for (name, text) in [("A [a].png", "there"), ("C [a].png", "shared")] {
            assert_eq!(std::fs::read_to_string(at(name)).expect("read"), text);
        }
    }

    #[test]
    fn looking_opens_no_file_and_a_repair_tells_equal_sizes_apart() {
        let temp = tempfile::tempdir().expect("temp");
        let (one, two) = (temp.path().join("1"), temp.path().join("2"));
        std::fs::write(&one, "one!").expect("write");
        std::fs::write(&two, "two!").expect("write");
        let before = bytes_read();
        BY_SIZE.with(|by_size| by_size.set(true));
        assert!(same_bytes(&one, &two));
        BY_SIZE.with(|by_size| by_size.set(false));
        assert_eq!(bytes_read(), before);
        assert!(!same_bytes(&one, &two));
    }
}
