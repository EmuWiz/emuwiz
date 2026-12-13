//! The form a multi-part cheat code must take for the core that will run it.
//!
//! A `.cht` file holds one `cheatN_code` string. RetroArch hands that string
//! to the core unchanged, and each core reads it its own way. Read from the
//! cores' sources (libretro, 2026-12-13) and from PANDORA's measurements:
//!
//! - **Gambatte** (Game Boy): splits parts on `;`. Current builds turn `+`
//!   into `;` first; the older packaged build (sha256 5427caf0…) does not, and
//!   silently ignores every part of a `+`-joined code.
//! - **Genesis Plus GX**: splits on `+`, but copies at most 255 characters of
//!   the string. A longer code loses its tail without a word. The cheat list
//!   keeps earlier entries, so a long code may be sent as several entries.
//! - **mGBA** and **melonDS**: read `+` (and spaces) between parts; no length
//!   limit is known.
//!
//! This is pure text: no file or process is touched here.

/// What a core needs done to a code so every part of it takes effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeForm {
    /// Send the code as written.
    AsWritten,
    /// One entry, parts joined by this separator.
    Joined(&'static str),
    /// Several entries, each of at most this many characters, split between
    /// parts joined by `+`.
    Chunked(usize),
}

/// Why a code cannot be made to work on a core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeFormError {
    /// One part is longer than the core reads.
    PartTooLong { part_len: usize, limit: usize },
}

impl std::fmt::Display for CodeFormError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PartTooLong { part_len, limit } => write!(
                f,
                "one part of this code is {part_len} characters, but this core reads only {limit}"
            ),
        }
    }
}

/// The form for a core, by its RetroArch library name (the folder name its
/// cheats live in). A core not listed takes codes as written.
pub fn form_for_core(core_library_name: &str) -> CodeForm {
    match core_library_name.to_ascii_lowercase().as_str() {
        "gambatte" => CodeForm::Joined(";"),
        "genesis plus gx" | "genesis plus gx wide" => CodeForm::Chunked(255),
        _ => CodeForm::AsWritten,
    }
}

/// The code as one or more strings for a core's cheat entries. The parts of
/// a code are what lies between `+`. A code with a single part, and any code
/// for a core that takes it as written, comes back unchanged.
pub fn codes_for_core(core_library_name: &str, code: &str) -> Result<Vec<String>, CodeFormError> {
    let parts: Vec<&str> = code.split('+').map(str::trim).collect();
    match form_for_core(core_library_name) {
        CodeForm::AsWritten => Ok(vec![code.to_string()]),
        CodeForm::Joined(separator) => Ok(vec![parts.join(separator)]),
        CodeForm::Chunked(limit) => {
            if code.len() <= limit {
                return Ok(vec![code.to_string()]);
            }
            let mut out: Vec<String> = Vec::new();
            for part in parts {
                if part.len() > limit {
                    return Err(CodeFormError::PartTooLong {
                        part_len: part.len(),
                        limit,
                    });
                }
                match out.last_mut() {
                    Some(last) if last.len() + 1 + part.len() <= limit => {
                        last.push('+');
                        last.push_str(part);
                    }
                    _ => out.push(part.to_string()),
                }
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEGA_MAN_V: &str = "030-4EB-E6A+C53-D8F-2AC+043-D9F-E6B";

    #[test]
    fn gambatte_gets_semicolons_so_old_and_new_builds_both_apply_every_part() {
        assert_eq!(
            codes_for_core("Gambatte", MEGA_MAN_V).unwrap(),
            ["030-4EB-E6A;C53-D8F-2AC;043-D9F-E6B"]
        );
        // One part has nothing to join.
        assert_eq!(
            codes_for_core("Gambatte", "030-4EB-E6A").unwrap(),
            ["030-4EB-E6A"]
        );
    }

    #[test]
    fn mgba_melonds_and_unknown_cores_are_left_alone() {
        for core in ["mGBA", "melonDS", "Snes9x", ""] {
            assert_eq!(codes_for_core(core, MEGA_MAN_V).unwrap(), [MEGA_MAN_V]);
        }
    }

    #[test]
    fn a_long_genesis_code_is_split_between_parts_never_cut() {
        let part = "0123AB:CDEF"; // 11 characters
        let code = vec![part; 25].join("+"); // 25 * 11 + 24 = 299 characters
        let out = codes_for_core("Genesis Plus GX", &code).unwrap();
        assert!(out.len() > 1);
        assert!(out.iter().all(|entry| entry.len() <= 255));
        // Every part survives, in order.
        assert_eq!(out.join("+"), code);
        // A short code is one entry, as written.
        assert_eq!(codes_for_core("Genesis Plus GX", "A+B").unwrap(), ["A+B"]);
    }

    #[test]
    fn a_single_part_longer_than_the_core_reads_is_refused() {
        let code = format!("{}+B", "X".repeat(300));
        assert_eq!(
            codes_for_core("Genesis Plus GX", &code),
            Err(CodeFormError::PartTooLong {
                part_len: 300,
                limit: 255
            })
        );
    }
}
