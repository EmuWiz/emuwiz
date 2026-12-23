//! Backups of an emulator's settings file are kept without the section that
//! can hold the player's login (PCSX2 `[Achievements]`, DuckStation
//! `[Cheevos]`): it would stay on disk after they log out. Undo puts the live
//! file's own section back where it stood.
//!
//! The header is read the way the emulators read it: any case, spaces inside
//! the brackets, a comment after `]`. A line that starts with `[`, mentions the
//! section's name and cannot be read as a header is an error, so callers write
//! nothing rather than risk a login landing in a backup.

/// The section a line opens. `Err` for an unreadable header that mentions
/// `section`.
fn section_name<'a>(
    emulator: &str,
    section: &str,
    line: &'a str,
) -> Result<Option<&'a str>, String> {
    // A byte-order mark in front of the first header must not hide it.
    let t = line.trim_start_matches('\u{feff}').trim();
    let Some(rest) = t.strip_prefix('[') else {
        return Ok(None);
    };
    let unreadable = || {
        Err(format!(
            "{emulator}'s settings file has a section header EmuWiz can't read safely, so it changed nothing."
        ))
    };
    let mentions = t
        .to_ascii_lowercase()
        .contains(&section.to_ascii_lowercase());
    let Some((inner, after)) = rest.split_once(']') else {
        return if mentions { unreadable() } else { Ok(None) };
    };
    let after = after.trim();
    if !after.is_empty() && !after.starts_with(';') && !after.starts_with('#') {
        return if mentions {
            unreadable()
        } else {
            Ok(Some(inner.trim()))
        };
    }
    Ok(Some(inner.trim()))
}

/// `text` without its `section`, and that section's own bytes with the line it
/// started on.
pub fn split_private(
    emulator: &str,
    section: &str,
    text: &str,
) -> Result<(String, Option<(usize, String)>), String> {
    let mut kept = String::new();
    let mut piece = String::new();
    let mut at = None;
    let mut inside = false;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        match section_name(emulator, section, line)? {
            Some(name) if name.eq_ignore_ascii_case(section) => {
                if at.is_some() {
                    return Err(format!(
                        "{emulator}'s settings file has two [{section}] sections, so EmuWiz changed nothing."
                    ));
                }
                at = Some(i);
                inside = true;
            }
            Some(_) => inside = false,
            None => {}
        }
        if inside {
            piece.push_str(line);
        } else {
            kept.push_str(line);
        }
    }
    Ok((kept, at.map(|i| (i, piece))))
}

/// The inverse of [`split_private`].
pub fn join_private(kept: &str, at: usize, piece: &str) -> String {
    let mut out = String::new();
    let mut lines = kept.split_inclusive('\n');
    for _ in 0..at {
        if let Some(l) = lines.next() {
            out.push_str(l);
        }
    }
    out.push_str(piece);
    for l in lines {
        out.push_str(l);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_byte_order_mark_before_the_first_login_header_does_not_hide_it() {
        // Made-up value, not a real login.
        let text = "\u{feff}[Cheevos]\nToken = made-up-value\n\n[Pad1]\nCross = Keyboard/X\n";
        let (kept, piece) = split_private("DuckStation", "Cheevos", text).unwrap();
        assert!(!kept.contains("made-up-value"));
        assert!(!kept.contains("Cheevos"));
        let (_, piece) = piece.unwrap();
        assert!(piece.contains("made-up-value"));
    }
}
