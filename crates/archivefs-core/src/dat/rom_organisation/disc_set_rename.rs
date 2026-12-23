//! Renaming a whole multi-disc set by its top sheet (owner decision
//! 2026-12-10): the playlist (`.m3u`), every disc sheet (`.cue`/`.gdi`) and
//! every track file it names are renamed consistently, the sheets' TEXT is
//! rewritten with the new names, and all of it is ONE journalled transaction
//! with ONE Undo (see `rename_apply::sheet_text` for the journalled rewrite).
//!
//! The set renames only when every referenced file is a plain file name of an
//! existing regular file in the sheet's own folder, all of them start with
//! the game's current name (so a consistent new name exists), none of the new
//! names is taken, and no other sheet outside the set names any of them.
//! Anything else is refused in words naming the file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::disc_sets::{SheetKind, display_name, is_plain_reference, parse_references, sheet_kind};

/// Sheets larger than this are not read (no real one is).
const MAX_SHEET_BYTES: u64 = 1 << 20;

/// A sheet read for the plan: path, kind, bytes, text, referenced names.
type ReadSheet = (PathBuf, SheetKind, Vec<u8>, String, Vec<String>);

/// One sheet whose text is rewritten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetRewrite {
    pub old_path: PathBuf,
    pub new_path: PathBuf,
    pub original: Vec<u8>,
    pub rewritten: Vec<u8>,
}

/// What renaming the set changes besides the top sheet's own file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscSetRename {
    /// Every other file of the set, old path to new path.
    pub members: Vec<(PathBuf, PathBuf)>,
    /// Every sheet of the set (the top sheet first) and its new text.
    pub rewrites: Vec<SheetRewrite>,
}

fn read_sheet(path: &Path) -> Result<(Vec<u8>, String), String> {
    let name = display_name(path);
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("{name} could not be read ({error}). Nothing was changed."))?;
    if !metadata.is_file() {
        return Err(format!(
            "{name} is not a regular file. Nothing was changed."
        ));
    }
    if metadata.len() > MAX_SHEET_BYTES {
        return Err(format!(
            "{name} is larger than 1 MiB, so it was not read. Nothing was changed."
        ));
    }
    let bytes = std::fs::read(path)
        .map_err(|error| format!("{name} could not be read ({error}). Nothing was changed."))?;
    let text = String::from_utf8(bytes.clone()).map_err(|_| {
        format!("{name} is not plain UTF-8 text, so its names cannot be rewritten safely. Nothing was changed.")
    })?;
    Ok((bytes, text))
}

/// Plans the rename of the set whose top sheet is `sheet` to `new_file_name`.
pub(crate) fn plan_disc_set(sheet: &Path, new_file_name: &str) -> Result<DiscSetRename, String> {
    let top_kind = sheet_kind(sheet).ok_or_else(|| {
        format!(
            "{} is not a playlist or cue sheet, so it has no disc set. Nothing was changed.",
            display_name(sheet)
        )
    })?;
    let folder = sheet.parent().ok_or("This sheet has no folder.")?;
    let old_stem = sheet
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .ok_or("This sheet has no name.")?;
    let new_stem = Path::new(new_file_name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .ok_or("The new name is empty.")?;

    // The set: the top sheet, the sheets it names, and every other file.
    let mut sheets: Vec<ReadSheet> = Vec::new();
    let mut files: BTreeSet<String> = BTreeSet::new();
    let mut queue = vec![(sheet.to_path_buf(), top_kind, 0usize)];
    while let Some((path, kind, depth)) = queue.pop() {
        let (bytes, text) = read_sheet(&path)?;
        let references = parse_references(kind, &text);
        for reference in &references {
            let name = display_name(&path);
            if !is_plain_reference(reference) {
                return Err(format!(
                    "{name} names {reference}, which is not a plain file name in its own folder, so the set cannot be renamed. Nothing was changed."
                ));
            }
            let target = folder.join(reference);
            // A member that is a 7z or RAR keeps its file name, so the set
            // cannot be renamed as one (owner decision 26 Nov 2026).
            if crate::dat::rename_policy::name_policy_by_name(&target)
                == crate::dat::rename_policy::NamePolicy::KeepsItsName
            {
                return Err(format!(
                    "{name} names {reference}, a 7z or RAR archive: {}, so the set cannot be renamed. Nothing was changed.",
                    crate::dat::rename_policy::KEEPS_ITS_NAME_WHY
                ));
            }
            let metadata = std::fs::symlink_metadata(&target).map_err(|_| {
                format!("{name} names {reference}, which is missing, so the set cannot be renamed. Nothing was changed.")
            })?;
            if !metadata.is_file() {
                return Err(format!(
                    "{name} names {reference}, which is not a regular file, so the set cannot be renamed. Nothing was changed."
                ));
            }
            if let Some(inner) = sheet_kind(&target) {
                if depth >= 1 {
                    return Err(format!(
                        "{reference} is a sheet nested more than one level deep, so the set cannot be renamed. Nothing was changed."
                    ));
                }
                if !files.contains(reference) {
                    queue.push((target, inner, depth + 1));
                }
            }
            files.insert(reference.clone());
        }
        sheets.push((path, kind, bytes, text, references));
    }
    if files.contains(&display_name(sheet)) {
        return Err("The sheet names itself. Nothing was changed.".into());
    }

    // One new name per file: the game's name replaced at the front.
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for name in &files {
        let Some(rest) = name.strip_prefix(&old_stem) else {
            return Err(format!(
                "{name} does not start with \"{old_stem}\", so the set cannot be renamed consistently. Nothing was changed."
            ));
        };
        let renamed = format!("{new_stem}{rest}");
        if !crate::dat::rename_apply::preflight::is_safe_basename(&renamed) || renamed.len() > 200 {
            return Err(format!(
                "{renamed} would not be a usable file name. Nothing was changed."
            ));
        }
        if std::fs::symlink_metadata(folder.join(&renamed)).is_ok() {
            return Err(format!(
                "{renamed} already exists, so the set is not renamed. Nothing is overwritten. Nothing was changed."
            ));
        }
        map.insert(name.clone(), renamed);
    }

    // No other sheet may name a file of the set.
    let in_set: BTreeSet<PathBuf> = sheets.iter().map(|(path, ..)| path.clone()).collect();
    for (path, text) in super::game_rename::folder_sidecars(folder)? {
        if in_set.contains(&path) {
            continue;
        }
        let names_a_member = files
            .iter()
            .chain(std::iter::once(&display_name(sheet)))
            .any(|name| text.contains(&name.to_lowercase()));
        if names_a_member {
            return Err(format!(
                "{} also names a file of this set, so the set is not renamed (it would break). Nothing was changed.",
                display_name(&path)
            ));
        }
    }

    let mut rewrites = Vec::new();
    for (path, kind, bytes, text, references) in &sheets {
        let rewritten = rewrite_sheet_text(*kind, text, &map)?;
        let expected: Vec<String> = references
            .iter()
            .map(|reference| map[reference].clone())
            .collect();
        if parse_references(*kind, &rewritten) != expected {
            return Err(format!(
                "{} could not be rewritten safely. Nothing was changed.",
                display_name(path)
            ));
        }
        let new_name = if path == sheet {
            new_file_name.to_string()
        } else {
            map[&display_name(path)].clone()
        };
        rewrites.push(SheetRewrite {
            old_path: path.clone(),
            new_path: folder.join(new_name),
            original: bytes.clone(),
            rewritten: rewritten.into_bytes(),
        });
    }
    // The top sheet first.
    rewrites.sort_by_key(|rewrite| rewrite.old_path != sheet);
    let members = files
        .iter()
        .map(|name| (folder.join(name), folder.join(&map[name])))
        .collect();
    Ok(DiscSetRename { members, rewrites })
}

/// `text` with every referenced file name replaced by its new name: only the
/// name tokens (a whole playlist line, a cue `FILE` name, a gdi file field),
/// never a blind substring replace.
pub(crate) fn rewrite_sheet_text(
    kind: SheetKind,
    text: &str,
    map: &BTreeMap<String, String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut seen_first_gdi_line = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start_matches('\u{feff}').trim();
        let rewritten = match kind {
            SheetKind::Playlist => {
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    line.to_string()
                } else {
                    match map.get(trimmed) {
                        Some(new) => line.replacen(trimmed, new, 1),
                        None => line.to_string(),
                    }
                }
            }
            SheetKind::Cue => rewrite_cue_line(line, map),
            SheetKind::Gdi => {
                if trimmed.is_empty() {
                    line.to_string()
                } else if !seen_first_gdi_line {
                    seen_first_gdi_line = true;
                    line.to_string()
                } else {
                    rewrite_gdi_line(line, map)
                }
            }
        };
        out.push_str(&rewritten);
    }
    Ok(out)
}

fn rewrite_cue_line(line: &str, map: &BTreeMap<String, String>) -> String {
    let body = line.trim_start_matches('\u{feff}');
    let lead = line.len() - body.len();
    let keyword_start = body.len() - body.trim_start().len();
    let after_ws = &body[keyword_start..];
    let Some((keyword, rest)) = after_ws.split_once(char::is_whitespace) else {
        return line.to_string();
    };
    if !keyword.eq_ignore_ascii_case("FILE") {
        return line.to_string();
    }
    let rest_start = lead + keyword_start + keyword.len();
    let rest_trimmed = rest.trim();
    let name = if let Some(quoted) = rest_trimmed.strip_prefix('"') {
        quoted.split_once('"').map(|(name, _)| name)
    } else {
        Some(match rest_trimmed.rsplit_once(char::is_whitespace) {
            Some((name, _file_type)) => name.trim(),
            None => rest_trimmed,
        })
    };
    let Some(name) = name else {
        return line.to_string();
    };
    let Some(new) = map.get(name) else {
        return line.to_string();
    };
    let tail = &line[rest_start..];
    let target = if rest_trimmed.starts_with('"') {
        format!("\"{name}\"")
    } else {
        name.to_string()
    };
    let replaced = tail.replacen(
        &target,
        &if rest_trimmed.starts_with('"') {
            format!("\"{new}\"")
        } else {
            new.clone()
        },
        1,
    );
    format!("{}{}", &line[..rest_start], replaced)
}

fn rewrite_gdi_line(line: &str, map: &BTreeMap<String, String>) -> String {
    let mut index = 0;
    let bytes = line.as_bytes();
    let mut field = 0;
    while index < bytes.len() {
        while index < bytes.len() && (bytes[index] as char).is_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let (token_start, token_end, quoted) = if bytes[index] == b'"' {
            let close = line[index + 1..]
                .find('"')
                .map_or(bytes.len(), |p| index + 1 + p);
            (index, (close + 1).min(bytes.len()), true)
        } else {
            let end = line[index..]
                .find(char::is_whitespace)
                .map_or(bytes.len(), |p| index + p);
            (index, end, false)
        };
        if field == 4 {
            let name = if quoted {
                &line[token_start + 1..token_end.saturating_sub(1).max(token_start + 1)]
            } else {
                &line[token_start..token_end]
            };
            if let Some(new) = map.get(name) {
                let replacement = if quoted {
                    format!("\"{new}\"")
                } else {
                    new.clone()
                };
                return format!(
                    "{}{}{}",
                    &line[..token_start],
                    replacement,
                    &line[token_end..]
                );
            }
            return line.to_string();
        }
        field += 1;
        index = token_end;
    }
    line.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn only_the_name_tokens_are_replaced() {
        let map = names(&[("Final (Disc 1).cue", "New (Disc 1).cue")]);
        let m3u = "#EXTM3U\n# Final (Disc 1).cue stays in a comment\nFinal (Disc 1).cue\r\n";
        let out = rewrite_sheet_text(SheetKind::Playlist, m3u, &map).unwrap();
        assert_eq!(
            out,
            "#EXTM3U\n# Final (Disc 1).cue stays in a comment\nNew (Disc 1).cue\r\n"
        );
        let map = names(&[("Final.bin", "New.bin")]);
        let cue = "REM Final.bin\nFILE \"Final.bin\" BINARY\n  TRACK 01 MODE2/2352\n";
        let out = rewrite_sheet_text(SheetKind::Cue, cue, &map).unwrap();
        assert_eq!(
            out,
            "REM Final.bin\nFILE \"New.bin\" BINARY\n  TRACK 01 MODE2/2352\n"
        );
        let gdi = "3\n1 0 4 2352 \"Final 1.bin\" 0\n2 450 0 2352 Final2.raw 0\n";
        let map = names(&[("Final 1.bin", "New 1.bin"), ("Final2.raw", "New2.raw")]);
        let out = rewrite_sheet_text(SheetKind::Gdi, gdi, &map).unwrap();
        assert_eq!(
            out,
            "3\n1 0 4 2352 \"New 1.bin\" 0\n2 450 0 2352 New2.raw 0\n"
        );
    }
}
