//! Reads Snes9x's own `.cht` cheat file (text form written by Snes9x 1.60+).
//!
//! Snes9x writes one block per cheat group:
//!
//! ```text
//! cheat
//!   name: Infinite Lives
//!   code: 7e0dbe=63
//!   enable
//! ```
//!
//! The name is free text, `code:` is `address=value` in hex (several joined
//! with `+`), and a bare `enable` line means the group was switched on.
//! Snes9x converts Game Genie and Pro Action Replay codes to this raw form
//! when it saves, so raw is what a player's file holds.
//!
//! This module only *reads*: it turns the text into RetroArch-style `.cht`
//! text so the existing, already-bounded RetroArch reader and the existing
//! import report can be reused, and it names every cheat it cannot turn into
//! a usable code. Nothing here writes a file or marks a cheat verified.

/// What reading one Snes9x file produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snes9xCht {
    /// RetroArch-style text holding only the cheats that can be used.
    pub retroarch_text: String,
    /// Cheats that were read as usable.
    pub usable: usize,
    /// One plain-English line per cheat that cannot be used, and why.
    pub unusable: Vec<String>,
    /// The file was not valid UTF-8 (names in an old encoding); unreadable
    /// characters were replaced so the cheats could still be read.
    pub names_approximate: bool,
}

/// Size of one record in Snes9x's older binary cheat file.
const CLASSIC_RECORD_BYTES: usize = 28;

/// True when `bytes` look like Snes9x's older binary cheat file: no text (a text file never holds a NUL byte), whole
/// 28-byte records. Reported by name, never read.
pub fn looks_like_classic_binary(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len().is_multiple_of(CLASSIC_RECORD_BYTES)
        && !bytes.starts_with(&[0xFF, 0xFE])
        && !bytes.starts_with(&[0xFE, 0xFF])
        && bytes.contains(&0)
}

/// Reads Snes9x's text format. `None` when the text is not that format (so the
/// caller can try another reader); a file that is that format but holds no
/// usable cheat still returns `Some` with the reasons.
pub fn parse_snes9x_cht(bytes: &[u8]) -> Option<Snes9xCht> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return None;
    }
    let names_approximate = std::str::from_utf8(bytes).is_err();
    let decoded = String::from_utf8_lossy(bytes);
    let text: &str = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
    // The text form always opens with a bare `cheat` line followed by
    // `name:`/`code:`. RetroArch files use `cheats = N` and `cheatN_...`, so
    // the two never overlap.
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next()? != "cheat" {
        return None;
    }
    if !lines
        .next()
        .is_some_and(|l| l.starts_with("name:") || l.starts_with("code:"))
    {
        return None;
    }

    struct Block {
        name: Option<String>,
        code: Option<String>,
        enabled: bool,
    }
    let mut blocks: Vec<Block> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line == "cheat" {
            blocks.push(Block {
                name: None,
                code: None,
                enabled: false,
            });
        } else if let Some(block) = blocks.last_mut() {
            if let Some(value) = line.strip_prefix("name:") {
                block.name = Some(value.trim().to_string());
            } else if let Some(value) = line.strip_prefix("code:") {
                block.code = Some(value.trim().to_string());
            } else if line == "enable" {
                block.enabled = true;
            }
        }
    }

    let mut out = String::new();
    let mut unusable = Vec::new();
    let mut usable = 0usize;
    for (position, block) in blocks.iter().enumerate() {
        let label = block
            .name
            .as_deref()
            .map(clean_name)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Cheat {}", position + 1));
        let Some(code) = block.code.as_deref().filter(|c| !c.is_empty()) else {
            unusable.push(format!("\"{label}\" has no code"));
            continue;
        };
        match to_retroarch_code(code) {
            Ok(converted) => {
                out.push_str(&format!(
                    "cheat{usable}_desc = \"{label}\"\ncheat{usable}_code = \"{converted}\"\ncheat{usable}_enable = {}\n",
                    block.enabled
                ));
                usable += 1;
            }
            Err(reason) => unusable.push(format!("\"{label}\": {reason}")),
        }
    }
    let retroarch_text = format!("cheats = {usable}\n{out}");
    Some(Snes9xCht {
        retroarch_text,
        usable,
        unusable,
        names_approximate,
    })
}

/// Name text safe to place inside a quoted `.cht` value.
fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '"' { '\'' } else { c })
        .take(120)
        .collect::<String>()
        .trim()
        .to_string()
}

/// `7e0dbe=63+7e0dbf=01` becomes the eight-hex-digit raw form RetroArch's
/// Snes9x core takes (`7E0DBE63+7E0DBF01`). A conditional code
/// (`address=cond?value`) or any other shape is refused with the reason.
fn to_retroarch_code(code: &str) -> Result<String, String> {
    let mut parts = Vec::new();
    for part in code.split('+').map(str::trim) {
        if part.contains('?') {
            return Err(
                "a conditional code (it only applies when another value is present); RetroArch's \
                 Snes9x core cannot take it, so it was not imported"
                    .to_string(),
            );
        }
        let Some((address, value)) = part.split_once('=') else {
            return Err(format!(
                "a code written in a form EmuWiz does not read ({} characters)",
                part.chars().count()
            ));
        };
        let (address, value) = (address.trim(), value.trim());
        let hex =
            |s: &str, digits: usize| s.len() == digits && s.chars().all(|c| c.is_ascii_hexdigit());
        if !hex(address, 6) || !hex(value, 2) {
            return Err("an address or value that is not 6 + 2 hex digits".to_string());
        }
        parts.push(format!(
            "{}{}",
            address.to_ascii_uppercase(),
            value.to_ascii_uppercase()
        ));
    }
    if parts.is_empty() {
        return Err("no code".to_string());
    }
    Ok(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "cheat\n  name: Infinite Lives\n  code: 7e0dbe=63\n  enable\n\ncheat\n  name: Only with item\n  code: 7e0dbe=00?63\n\ncheat\n  name: Two bytes\n  code: 7e0dbe=63+7e0dbf=01\n\n";

    #[test]
    fn usable_cheats_become_raw_codes_and_keep_their_enabled_state() {
        let read = parse_snes9x_cht(FILE.as_bytes()).unwrap();
        assert_eq!(read.usable, 2);
        assert!(read.retroarch_text.contains("cheat0_code = \"7E0DBE63\""));
        assert!(read.retroarch_text.contains("cheat0_enable = true"));
        assert!(
            read.retroarch_text
                .contains("cheat1_code = \"7E0DBE63+7E0DBF01\"")
        );
        assert!(read.retroarch_text.contains("cheat1_enable = false"));
    }

    #[test]
    fn a_conditional_code_is_named_not_dropped_quietly() {
        let read = parse_snes9x_cht(FILE.as_bytes()).unwrap();
        assert_eq!(read.unusable.len(), 1);
        assert!(read.unusable[0].contains("Only with item"));
        assert!(read.unusable[0].contains("conditional"));
    }

    #[test]
    fn names_in_an_old_encoding_are_read_and_flagged_not_dropped() {
        // "Vidas infinitas \xe9" is Latin-1, not valid UTF-8.
        let bytes = b"cheat\n  name: Vidas \xe9\n  code: 7e0dbe=63\n  enable\n";
        let read = parse_snes9x_cht(bytes).unwrap();
        assert_eq!(read.usable, 1);
        assert!(read.names_approximate);
        assert!(read.retroarch_text.contains("cheat0_code = \"7E0DBE63\""));
        assert!(!parse_snes9x_cht(FILE.as_bytes()).unwrap().names_approximate);
    }

    #[test]
    fn a_retroarch_file_is_not_read_as_snes9x() {
        assert!(
            parse_snes9x_cht(b"cheats = 1\ncheat0_desc = \"x\"\ncheat0_code = \"y\"\n").is_none()
        );
        assert!(parse_snes9x_cht(b"[Cheat]\nname = x\n").is_none());
    }

    #[test]
    fn a_name_cannot_break_out_of_its_quotes() {
        let text = "cheat\n  name: a\" \u{7}b\n  code: 7e0dbe=63\n";
        let read = parse_snes9x_cht(text.as_bytes()).unwrap();
        assert!(read.retroarch_text.contains("cheat0_desc = \"a' b\""));
    }

    #[test]
    fn bad_addresses_are_refused() {
        let read = parse_snes9x_cht(
            b"cheat\n  name: x\n  code: 7e0dbe=6\n\ncheat\n  name: y\n  code: zz\n",
        )
        .unwrap();
        assert_eq!(read.usable, 0);
        assert_eq!(read.unusable.len(), 2);
    }

    #[test]
    fn the_older_binary_file_is_recognised_by_size_and_content_only() {
        let mut classic = vec![0u8; 28 * 2];
        classic[2] = 0xBE;
        classic[8] = b'A';
        assert!(looks_like_classic_binary(&classic));
        assert!(!looks_like_classic_binary(FILE.as_bytes()));
        assert!(!looks_like_classic_binary(&[]));
    }
}
