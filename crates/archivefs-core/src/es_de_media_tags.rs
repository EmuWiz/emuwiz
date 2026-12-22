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

use crate::es_de_gamelist_relink::{decode, encode, replace_checked, seal};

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
    let spans = tag_spans(xml).ok_or("not well-formed XML, so it was not changed")?;
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut left = Vec::new();
    let mut used = BTreeSet::new();
    for (old, new) in renames {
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
            edits.push((start, end, encode(&changed)));
            continue;
        };
        let mut changed = text[..leading + cut + 1].to_string();
        changed.push_str(&new_name);
        changed.push_str(&text[text.len() - trailing..]);
        edits.push((start, end, encode(&changed)));
    }
    if edits.is_empty() {
        return Ok(if left.is_empty() {
            None
        } else {
            Some((xml.to_string(), 0, left))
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
    Ok(Some((out, edits.len(), left)))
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

/// Changes the tags of the gamelist `file` that name each `old` to name `new`:
/// the user's own file, a backup kept first, read again just before it is
/// replaced and left alone if it changed. `Err` is the plain reason nothing
/// was changed.
pub fn retag_gamelist(
    file: &Path,
    bases: &[PathBuf],
    renames: &[(PathBuf, PathBuf)],
    stamp: u64,
) -> Result<Retagged, String> {
    if std::fs::symlink_metadata(file).is_err() {
        return Ok(Retagged::default());
    }
    let first = seal(file)?;
    let text = std::str::from_utf8(&first.bytes).map_err(|_| "not UTF-8 text".to_string())?;
    let Some((new_text, tags, left)) = retag_text(text, bases, renames)? else {
        return Ok(Retagged::default());
    };
    if tags == 0 {
        return Ok(Retagged {
            left,
            ..Retagged::default()
        });
    }
    let backup = replace_checked(file, &first, &new_text, stamp)?;
    Ok(Retagged {
        tags,
        backup: Some(backup),
        left,
    })
}

#[cfg(test)]
#[path = "es_de_media_tags_tests.rs"]
mod tests;
