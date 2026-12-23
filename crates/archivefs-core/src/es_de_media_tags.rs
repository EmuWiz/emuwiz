//! An ES-DE gamelist that names a downloaded picture, video or manual by an
//! explicit tag (`<image>`, `<thumbnail>`, `<marquee>`, `<video>`, ...).
//!
//! When EmuWiz renames such a file to follow its game, the tag that names it
//! is changed in the same step, so the gamelist does not point at nothing.
//! Only the last name in the tag's text changes: whatever stands before it
//! (`./media/covers/`, an absolute folder) stays exactly as it was, and every
//! other byte of the gamelist stays as it was.
//!
//! Nothing is guessed. A picture is followed only when exactly one tag in the
//! gamelist names it and that tag resolves, from a known base, to the very
//! file. A picture that several tags name (a shared picture), a tag that
//! cannot be resolved, or a gamelist that is not well-formed is left alone and
//! the picture keeps its name.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use crate::es_de_gamelist_relink::{Seal, decode, encode, replace_checked, seal};
use serde::{Deserialize, Serialize};

/// Text span of every plain-text child element of a `<game>` or `<folder>`
/// other than `<path>`, found by XML tokenising (a comment, CDATA section or
/// processing instruction is never taken for one). `None` when the text is
/// not well-formed XML.
fn tag_spans(xml: &str) -> Option<Vec<(usize, usize)>> {
    use quick_xml::events::Event;
    if let Some(rest) = xml.strip_prefix('\u{feff}') {
        let by = xml.len() - rest.len();
        return tag_spans(rest).map(|spans| {
            spans
                .into_iter()
                .map(|(start, end)| (start + by, end + by))
                .collect()
        });
    }
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut stack: Vec<Vec<u8>> = Vec::new();
    // Where the open child's text starts, and whether it is plain text.
    let mut open: Option<(usize, bool)> = None;
    let mut spans = Vec::new();
    loop {
        let before = usize::try_from(reader.buffer_position()).ok()?;
        match reader.read_event().ok()? {
            Event::Start(start) => {
                if let Some((_, plain)) = &mut open {
                    *plain = false;
                }
                let name = start.name().as_ref().to_vec();
                if open.is_none()
                    && stack.len() == 2
                    && matches!(stack[1].as_slice(), b"game" | b"folder")
                    && name != b"path"
                {
                    open = Some((usize::try_from(reader.buffer_position()).ok()?, true));
                }
                stack.push(name);
            }
            Event::End(_) => {
                if stack.len() == 3
                    && let Some((start, plain)) = open.take()
                    && plain
                {
                    spans.push((start, before));
                }
                stack.pop();
            }
            Event::Empty(_) | Event::CData(_) | Event::Comment(_) | Event::PI(_) => {
                if let Some((_, plain)) = &mut open {
                    *plain = false;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    stack.is_empty().then_some(spans)
}

/// `value` as a file under one of `bases`, without `.` parts; `None` for a
/// name that leaves its base (`..`) or is empty.
fn resolve(value: &str, bases: &[PathBuf]) -> Vec<PathBuf> {
    let value = value.trim();
    if value.is_empty() || value.contains('\0') {
        return Vec::new();
    }
    let path = Path::new(value);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Vec::new();
    }
    let clean = |path: &Path| -> PathBuf {
        path.components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect()
    };
    if path.is_absolute() {
        return vec![clean(path)];
    }
    bases.iter().map(|base| clean(&base.join(path))).collect()
}

/// The spans of the tags in `xml` whose text names `file`.
fn naming(
    xml: &str,
    spans: &[(usize, usize)],
    bases: &[PathBuf],
    file: &Path,
) -> Vec<(usize, usize)> {
    spans
        .iter()
        .copied()
        .filter(|&(start, end)| {
            decode(&xml[start..end])
                .is_some_and(|text| resolve(&text, bases).iter().any(|found| found == file))
        })
        .collect()
}

/// Whether the gamelist `xml` names `file` in a way this module can follow:
/// exactly one tag resolves to it and the name occurs nowhere else in the
/// text. `Err` carries the plain reason it cannot be followed.
pub fn followable(xml: &str, bases: &[PathBuf], file: &Path) -> Result<(), String> {
    let name = file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let spans = tag_spans(xml).ok_or_else(|| {
        "the ES-DE gamelist is not well-formed XML, so the picture was left as it was".to_string()
    })?;
    let tags = naming(xml, &spans, bases, file);
    let decoded = decode(xml).unwrap_or_else(|| xml.to_string());
    let seen = decoded.matches(&name).count();
    match tags.len() {
        0 => Err("the ES-DE gamelist names this file in a way EmuWiz cannot follow, so it was left as it was".into()),
        1 if seen == 1 => Ok(()),
        1 => Err("the ES-DE gamelist mentions this file name more than once, so it was left as it was".into()),
        _ => Err("several games in the ES-DE gamelist use this picture, so it was left as it was".into()),
    }
}

/// `xml` with, for each `(old, new)`, the one tag that names `old` changed to
/// name `new` (only its last name changes). Returns the text, the tags
/// changed, and why any were left. `Ok(None)` when no tag names any `old`.
pub fn retag_text(
    xml: &str,
    bases: &[PathBuf],
    renames: &[(PathBuf, PathBuf)],
) -> Result<Option<(String, usize, Vec<String>)>, String> {
    retag_text_with(xml, bases, renames)
        .map(|found| found.map(|(text, changes, left)| (text, changes.len(), left)))
}

/// The text with its tags changed, each tag changed (rename index, text
/// before, text after) and why any were left.
pub type Retext = (String, Vec<(usize, String, String)>, Vec<String>);

/// [`retag_text`] also returning each tag changed, as its text before and
/// after (decoded), so a change can be recorded and put back by its text.
pub fn retag_text_with(
    xml: &str,
    bases: &[PathBuf],
    renames: &[(PathBuf, PathBuf)],
) -> Result<Option<Retext>, String> {
    let spans = tag_spans(xml).ok_or("not well-formed XML, so it was not changed")?;
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut changes: Vec<(usize, String, String)> = Vec::new();
    let mut left = Vec::new();
    let mut used = BTreeSet::new();
    for (index, (old, new)) in renames.iter().enumerate() {
        let tags = naming(xml, &spans, bases, old);
        match tags.len() {
            0 => continue,
            1 => {}
            _ => {
                left.push(format!(
                    "{} is named by several tags, so they were left as they were",
                    old.display()
                ));
                continue;
            }
        }
        let (start, end) = tags[0];
        if !used.insert((start, end)) {
            continue;
        }
        let Some(text) = decode(&xml[start..end]) else {
            continue;
        };
        let Some(new_name) = new
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        let leading = text.len() - text.trim_start().len();
        let trailing = text.len() - text.trim_end().len();
        let core = &text[leading..text.len() - trailing];
        let Some(cut) = core.rfind('/') else {
            // A bare name: the whole text is the file name.
            let mut changed = text[..leading].to_string();
            changed.push_str(&new_name);
            changed.push_str(&text[text.len() - trailing..]);
            changes.push((index, text.clone(), changed.clone()));
            edits.push((start, end, encode(&changed)));
            continue;
        };
        let mut changed = text[..leading + cut + 1].to_string();
        changed.push_str(&new_name);
        changed.push_str(&text[text.len() - trailing..]);
        changes.push((index, text.clone(), changed.clone()));
        edits.push((start, end, encode(&changed)));
    }
    if edits.is_empty() {
        return Ok(if left.is_empty() {
            None
        } else {
            Some((xml.to_string(), Vec::new(), left))
        });
    }
    edits.sort();
    let mut out = String::with_capacity(xml.len());
    let mut last = 0;
    for (start, end, text) in &edits {
        out.push_str(&xml[last..*start]);
        out.push_str(text);
        last = *end;
    }
    out.push_str(&xml[last..]);
    if tag_spans(&out).is_none() {
        return Err("the updated text would not be well-formed XML, so it was not changed".into());
    }
    Ok(Some((out, changes, left)))
}

/// One gamelist change, written to History before the first change is made:
/// the gamelist, its fingerprint before and after, each tag's text before and
/// after, and each picture (from, to, identity). A stop part-way leaves the
/// gamelist and the pictures each at one of their two names; this is what
/// start-up compares them with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagStep {
    pub gamelist: PathBuf,
    pub before_sha: String,
    pub after_sha: String,
    pub tags: Vec<(String, String)>,
    pub pictures: Vec<(PathBuf, PathBuf, (u64, u64, u64))>,
}

/// SHA-256 of `bytes`, in hex.
pub fn fingerprint(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `xml` with every tag whose text is a pair's first text changed to its
/// second text. `Ok(None)` when no tag is found for a pair; `Err` when a text
/// is named by more than one tag or the result is not well-formed.
pub fn swap_tags(xml: &str, pairs: &[(String, String)]) -> Result<Option<String>, String> {
    let spans = tag_spans(xml).ok_or("not well-formed XML, so it was not changed")?;
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for (from, to) in pairs {
        let found: Vec<(usize, usize)> = spans
            .iter()
            .copied()
            .filter(|&(start, end)| decode(&xml[start..end]).is_some_and(|text| &text == from))
            .collect();
        match found.as_slice() {
            [] => return Ok(None),
            [(start, end)] => edits.push((*start, *end, encode(to))),
            _ => return Err("more than one tag has this text, so nothing was changed".into()),
        }
    }
    edits.sort();
    let mut out = String::with_capacity(xml.len());
    let mut last = 0;
    for (start, end, text) in &edits {
        out.push_str(&xml[last..*start]);
        out.push_str(text);
        last = *end;
    }
    out.push_str(&xml[last..]);
    if tag_spans(&out).is_none() {
        return Err("the updated text would not be well-formed XML, so it was not changed".into());
    }
    Ok(Some(out))
}

/// A gamelist change worked out but not yet written.
#[derive(Debug, Clone)]
pub struct Prepared {
    first: Seal,
    new_text: String,
    /// Each tag changed: the index of its rename, its text before and after.
    pub changes: Vec<(usize, String, String)>,
    pub left: Vec<String>,
    pub before_sha: String,
    pub after_sha: String,
}

/// Works out the tag changes for `renames` in the gamelist `file` without
/// writing anything. `Ok(None)` when no tag names any of them.
pub fn prepare_retag(
    file: &Path,
    bases: &[PathBuf],
    renames: &[(PathBuf, PathBuf)],
) -> Result<Option<Prepared>, String> {
    if std::fs::symlink_metadata(file).is_err() {
        return Ok(None);
    }
    let first = seal(file)?;
    let text = std::str::from_utf8(&first.bytes).map_err(|_| "not UTF-8 text".to_string())?;
    let Some((new_text, changes, left)) = retag_text_with(text, bases, renames)? else {
        return Ok(None);
    };
    Ok(Some(Prepared {
        before_sha: fingerprint(&first.bytes),
        after_sha: fingerprint(new_text.as_bytes()),
        first,
        new_text,
        changes,
        left,
    }))
}

/// Writes a [`Prepared`] change: the user's own file, a backup kept first,
/// read again just before it is replaced and left alone if it changed.
/// Returns the backup.
pub fn commit_retag(file: &Path, prepared: &Prepared, stamp: u64) -> Result<PathBuf, String> {
    replace_checked(file, &prepared.first, &prepared.new_text, stamp)
}

/// The outcome of [`retag_gamelist`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Retagged {
    /// Tags changed.
    pub tags: usize,
    /// The backup kept beside the gamelist, when it was rewritten.
    pub backup: Option<PathBuf>,
    /// Why some tags were left.
    pub left: Vec<String>,
}

/// Changes the tags of the gamelist `file` that name each `old` to name `new`
/// (prepare, then commit). `Err` is the plain reason nothing was changed.
pub fn retag_gamelist(
    file: &Path,
    bases: &[PathBuf],
    renames: &[(PathBuf, PathBuf)],
    stamp: u64,
) -> Result<Retagged, String> {
    let Some(prepared) = prepare_retag(file, bases, renames)? else {
        return Ok(Retagged::default());
    };
    if prepared.changes.is_empty() {
        return Ok(Retagged {
            left: prepared.left,
            ..Retagged::default()
        });
    }
    let backup = commit_retag(file, &prepared, stamp)?;
    Ok(Retagged {
        tags: prepared.changes.len(),
        backup: Some(backup),
        left: prepared.left,
    })
}

#[cfg(test)]
#[path = "es_de_media_tags_tests.rs"]
mod tests;
