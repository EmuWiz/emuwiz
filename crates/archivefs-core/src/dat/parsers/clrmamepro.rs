//! ClrMamePro text format DAT file parser.
//!
//! Parses the line-oriented ClrMamePro format used by TOSEC and some other DAT
//! catalogues. The format uses `clrmamepro (...)` for header metadata and
//! `game (...)` / `rom (...)` blocks for entries.
//!
//! Two game-block styles are supported:
//!
//! * Single-line: `game ( name "Game Name" ... )`
//! * Multi-line:  `game (\n\tname "Game Name"\n\t...\n)`
//!
//! The same two styles apply to ROM blocks.
//!
//! Stage 2a preserves game and ROM key/value fields this line parser can
//! observe safely. Nested `disk (...)`, `sample (...)`, `biosset (...)`,
//! `device_ref (...)`, `part (...)`, `dataarea (...)`, and `diskarea (...)`
//! blocks remain intentionally unparsed: the current single-block state
//! machine cannot represent them without restructuring. A game holding any of
//! them, or anything else that was not understood, keeps
//! `unsupported_structure = true`, and set classification stays fail-closed for
//! it. Only a game of which every field was read, with each file in one
//! `rom ( ... )` line, is known to list nothing more than those files.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use super::super::classification::{DatContentClassification, DatOriginalMetadata};
use super::super::hash::{normalise_crc32, normalise_md5, normalise_sha1, normalise_sha256};
use super::super::limits::DatLimits;
use super::super::model::{
    DatEcosystem, DatFormat, DatGameEntry, DatPackingPolicy, DatRomEntry, DatSource, ParsedDat,
};
use super::super::parser::{DiagnosticSeverity, ParseError, ParseOutcome, ParseWarning};
use encoding_rs::WINDOWS_1252;

/// The entries as they are written. Whether one stands for a whole game is
/// judged afterwards, by [`super::parse_dat_file`].
pub fn parse_clrmamepro(path: &Path, limits: DatLimits) -> Result<ParseOutcome, ParseError> {
    parse_clrmamepro_with_sink(path, limits, super::EntrySink::collect())
}

pub(super) fn parse_clrmamepro_with_sink(
    path: &Path,
    limits: DatLimits,
    mut games: super::EntrySink<'_>,
) -> Result<ParseOutcome, ParseError> {
    let metadata = std::fs::metadata(path).map_err(|error| ParseError::Io {
        path: path.to_path_buf(),
        error,
    })?;
    let size = metadata.len();
    if size > limits.max_file_size {
        return Err(ParseError::FileTooLarge {
            path: path.to_path_buf(),
            size,
            limit: limits.max_file_size,
        });
    }

    let file = File::open(path).map_err(|error| ParseError::Io {
        path: path.to_path_buf(),
        error,
    })?;
    // ClrMamePro DATs are line-oriented legacy catalogue files. Read one line
    // at a time so input size does not create a second whole-file allocation
    // before the typed catalogue model is built. Real-world preservation
    // catalogues sometimes retain Windows-1252 titles; decode each line with
    // the same deterministic fallback used by the former whole-file path.
    let mut reader = BufReader::with_capacity(64 * 1024, file);

    let mut warnings: Vec<ParseWarning> = Vec::new();
    let mut raw_line = Vec::new();
    let mut byte_offset = 0usize;
    let mut line_number = 0usize;
    let mut legacy_warning_recorded = false;

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut version: Option<String> = None;
    let mut author: Option<String> = None;
    let mut clrmamepro_header: Vec<String> = Vec::new();

    let mut in_clrmamepro = false;
    let mut in_game = false;
    let mut in_rom = false;
    let mut current_game_name: Option<String> = None;
    let mut current_game_desc: Option<String> = None;
    let mut current_game_clone_of: Option<String> = None;
    let mut current_game_fidelity = CurrentGameFidelity::default();
    let mut current_rom_name: Option<String> = None;
    let mut current_rom_size: Option<u64> = None;
    let mut current_rom_crc: Option<String> = None;
    let mut current_rom_md5: Option<String> = None;
    let mut current_rom_sha1: Option<String> = None;
    let mut current_rom_sha256: Option<String> = None;
    let mut current_rom_status: Option<String> = None;
    let mut current_rom_merge: Option<String> = None;
    let mut current_rom_date: Option<String> = None;
    let mut current_rom_loadflag: Option<String> = None;
    let mut current_rom_fidelity = CurrentRomFidelity::default();
    let mut current_roms: Vec<DatRomEntry> = Vec::new();
    // Something in the current game was not understood, so it may list more
    // than what was read.
    let mut unread = false;

    loop {
        raw_line.clear();
        let read = read_bounded_line(
            &mut reader,
            &mut raw_line,
            limits
                .max_identifier_length
                .saturating_add(limits.max_description_length)
                .saturating_add(16 * 1024),
            path,
        )?;
        if read == 0 {
            break;
        }
        line_number += 1;
        let line_offset = byte_offset;
        byte_offset = byte_offset.saturating_add(read);
        while raw_line
            .last()
            .is_some_and(|byte| *byte == b'\n' || *byte == b'\r')
        {
            raw_line.pop();
        }
        let (line, decoded_windows_1252) = match String::from_utf8(raw_line.clone()) {
            Ok(line) => (line, false),
            Err(error) => {
                let bytes = error.into_bytes();
                let (decoded, _, _) = WINDOWS_1252.decode(&bytes);
                (decoded.into_owned(), true)
            }
        };
        if decoded_windows_1252 && !legacy_warning_recorded {
            if warnings.len() < limits.max_warnings {
                warnings.push(ParseWarning {
                    byte_offset: Some(line_offset),
                    line: Some(line_number),
                    column: None,
                    context: String::new(),
                    message: "decoded non-UTF-8 ClrMamePro text as Windows-1252".to_string(),
                    severity: DiagnosticSeverity::Warning,
                    code: "legacy_windows_1252",
                });
            }
            legacy_warning_recorded = true;
        }
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() {
            continue;
        }

        if trimmed_line == "clrmamepro (" {
            in_clrmamepro = true;
            continue;
        }
        if in_clrmamepro && trimmed_line == ")" {
            in_clrmamepro = false;
            continue;
        }
        if in_clrmamepro {
            clrmamepro_header.push(trimmed_line.to_string());
            parse_header_field(
                trimmed_line,
                &mut name,
                &mut description,
                &mut version,
                &mut author,
                &limits,
                line_offset,
                line_number,
                &mut warnings,
            );
            continue;
        }

        if trimmed_line.starts_with("game (") {
            let inner = extract_inner(trimmed_line, "game (");
            let is_closed = trimmed_line.ends_with(')')
                && trimmed_line.len() > "game ()".len()
                && inner.is_some();

            // The game before was never closed.
            unread |= in_game || in_rom;
            emit_rom_flush(
                &mut current_rom_name,
                &mut current_rom_size,
                &mut current_rom_crc,
                &mut current_rom_md5,
                &mut current_rom_sha1,
                &mut current_rom_sha256,
                &mut current_rom_status,
                &mut current_rom_merge,
                &mut current_rom_date,
                &mut current_rom_loadflag,
                &mut current_rom_fidelity,
                &mut current_roms,
                &mut in_rom,
            );
            emit_game(
                &mut current_game_name,
                &mut current_game_desc,
                &mut current_game_clone_of,
                &mut current_game_fidelity,
                &mut unread,
                &mut current_roms,
                &mut games,
                &limits,
            )?;

            current_game_name = None;
            current_game_desc = None;
            current_game_clone_of = None;
            current_roms = Vec::new();
            unread = false;

            if let Some(inner) = inner {
                let mut known = true;
                let whole = apply_kvs(inner, &mut |k, v| match k {
                    "name" => {
                        if v.len() <= limits.max_identifier_length {
                            current_game_name = Some(v.to_string());
                        }
                    }
                    "description" => {
                        current_game_desc = Some(v.to_string());
                    }
                    "cloneof" => current_game_clone_of = Some(v.to_string()),
                    "romof" => current_game_fidelity.rom_of = Some(v.to_string()),
                    "sampleof" => current_game_fidelity.sample_of = Some(v.to_string()),
                    "isbios" => current_game_fidelity.is_bios = Some(v.to_string()),
                    "runnable" => current_game_fidelity.runnable = Some(v.to_string()),
                    _ => known &= GAME_NOTES.contains(&k),
                });
                unread |= !(whole && known);
            }

            if is_closed {
                emit_game(
                    &mut current_game_name,
                    &mut current_game_desc,
                    &mut current_game_clone_of,
                    &mut current_game_fidelity,
                    &mut unread,
                    &mut current_roms,
                    &mut games,
                    &limits,
                )?;
                current_game_name = None;
                current_game_desc = None;
                current_game_clone_of = None;
                current_roms = Vec::new();
                in_game = false;
            } else {
                in_game = true;
            }
            in_rom = false;
        } else if trimmed_line == ")" {
            if in_rom {
                emit_rom_flush(
                    &mut current_rom_name,
                    &mut current_rom_size,
                    &mut current_rom_crc,
                    &mut current_rom_md5,
                    &mut current_rom_sha1,
                    &mut current_rom_sha256,
                    &mut current_rom_status,
                    &mut current_rom_merge,
                    &mut current_rom_date,
                    &mut current_rom_loadflag,
                    &mut current_rom_fidelity,
                    &mut current_roms,
                    &mut in_rom,
                );
            }
            if in_game {
                emit_game(
                    &mut current_game_name,
                    &mut current_game_desc,
                    &mut current_game_clone_of,
                    &mut current_game_fidelity,
                    &mut unread,
                    &mut current_roms,
                    &mut games,
                    &limits,
                )?;
                current_game_name = None;
                current_game_desc = None;
                current_game_clone_of = None;
                current_roms = Vec::new();
                in_game = false;
            }
        } else if trimmed_line.starts_with("rom (") {
            let inner = extract_inner(trimmed_line, "rom (");
            let is_closed = trimmed_line.ends_with(')') && inner.is_some();

            emit_rom_flush(
                &mut current_rom_name,
                &mut current_rom_size,
                &mut current_rom_crc,
                &mut current_rom_md5,
                &mut current_rom_sha1,
                &mut current_rom_sha256,
                &mut current_rom_status,
                &mut current_rom_merge,
                &mut current_rom_date,
                &mut current_rom_loadflag,
                &mut current_rom_fidelity,
                &mut current_roms,
                &mut in_rom,
            );

            if let Some(ref game_name) = current_game_name
                && current_roms.len() >= limits.max_roms_per_entry
            {
                return Err(ParseError::RomsPerEntryExceeded {
                    game_name: game_name.clone(),
                    count: current_roms.len(),
                    limit: limits.max_roms_per_entry,
                });
            }

            current_rom_name = None;
            current_rom_size = None;
            current_rom_crc = None;
            current_rom_md5 = None;
            current_rom_sha1 = None;
            current_rom_sha256 = None;
            current_rom_status = None;
            current_rom_merge = None;
            current_rom_date = None;

            let mut read = is_closed && in_game;
            if let Some(inner) = inner {
                let mut seen: Vec<String> = Vec::new();
                let whole = apply_kvs(inner, &mut |k, v| {
                    read &= !seen.iter().any(|key| key == k);
                    seen.push(k.to_string());
                    read &= apply_rom_kv(
                        k,
                        v,
                        &mut current_rom_name,
                        &mut current_rom_size,
                        &mut current_rom_crc,
                        &mut current_rom_md5,
                        &mut current_rom_sha1,
                        &mut current_rom_sha256,
                        &mut current_rom_status,
                        &mut current_rom_merge,
                        &mut current_rom_date,
                        &mut current_rom_loadflag,
                        &mut current_rom_fidelity,
                    );
                });
                read &= whole;
            }
            // A file over several lines ends its game too early (its own `)`),
            // and one without a name is dropped.
            unread |= !read || current_rom_name.is_none();

            if is_closed {
                // Need to signal we have a ROM to emit before the flush call.
                in_rom = true;
                emit_rom_flush(
                    &mut current_rom_name,
                    &mut current_rom_size,
                    &mut current_rom_crc,
                    &mut current_rom_md5,
                    &mut current_rom_sha1,
                    &mut current_rom_sha256,
                    &mut current_rom_status,
                    &mut current_rom_merge,
                    &mut current_rom_date,
                    &mut current_rom_loadflag,
                    &mut current_rom_fidelity,
                    &mut current_roms,
                    &mut in_rom,
                );
            } else {
                in_rom = true;
            }
        } else if in_rom {
            apply_kvs(trimmed_line, &mut |k, v| {
                apply_rom_kv(
                    k,
                    v,
                    &mut current_rom_name,
                    &mut current_rom_size,
                    &mut current_rom_crc,
                    &mut current_rom_md5,
                    &mut current_rom_sha1,
                    &mut current_rom_sha256,
                    &mut current_rom_status,
                    &mut current_rom_merge,
                    &mut current_rom_date,
                    &mut current_rom_loadflag,
                    &mut current_rom_fidelity,
                );
            });
        } else if in_game {
            if let Some(inner) = trimmed_line.strip_suffix(')') {
                // This `)` might be inline with game attributes
                unread = true;
                apply_kvs(inner, &mut |k, v| {
                    if k == "name" {
                        current_game_name = Some(v.to_string());
                    } else if k == "description" {
                        current_game_desc = Some(v.to_string());
                    } else if k == "cloneof" {
                        current_game_clone_of = Some(v.to_string());
                    } else if k == "romof" {
                        current_game_fidelity.rom_of = Some(v.to_string());
                    } else if k == "sampleof" {
                        current_game_fidelity.sample_of = Some(v.to_string());
                    } else if k == "isbios" {
                        current_game_fidelity.is_bios = Some(v.to_string());
                    } else if k == "runnable" {
                        current_game_fidelity.runnable = Some(v.to_string());
                    }
                });
                in_game = false;
            } else {
                let mut known = true;
                let whole = apply_kvs(trimmed_line, &mut |k, v| {
                    if k == "name" {
                        current_game_name = Some(v.to_string());
                    } else if k == "description" {
                        current_game_desc = Some(v.to_string());
                    } else if k == "cloneof" {
                        current_game_clone_of = Some(v.to_string());
                    } else if k == "romof" {
                        current_game_fidelity.rom_of = Some(v.to_string());
                    } else if k == "sampleof" {
                        current_game_fidelity.sample_of = Some(v.to_string());
                    } else if k == "isbios" {
                        current_game_fidelity.is_bios = Some(v.to_string());
                    } else if k == "runnable" {
                        current_game_fidelity.runnable = Some(v.to_string());
                    } else {
                        known &= GAME_NOTES.contains(&k);
                    }
                });
                unread |= !(whole && known);
            }
        }
    }

    if in_game || in_rom {
        return Err(ParseError::MalformedXml {
            detail: "unterminated ClrMamePro game or ROM block".into(),
            byte_offset: Some(byte_offset),
        });
    }

    emit_rom_flush(
        &mut current_rom_name,
        &mut current_rom_size,
        &mut current_rom_crc,
        &mut current_rom_md5,
        &mut current_rom_sha1,
        &mut current_rom_sha256,
        &mut current_rom_status,
        &mut current_rom_merge,
        &mut current_rom_date,
        &mut current_rom_loadflag,
        &mut current_rom_fidelity,
        &mut current_roms,
        &mut in_rom,
    );
    emit_game(
        &mut current_game_name,
        &mut current_game_desc,
        &mut current_game_clone_of,
        &mut current_game_fidelity,
        &mut unread,
        &mut current_roms,
        &mut games,
        &limits,
    )?;

    let ecosystem =
        detect_clrmamepro_ecosystem(&name, &description, &version, &author, &clrmamepro_header);

    let source = DatSource {
        format: DatFormat::ClrMamePro,
        ecosystem,
        file_path: path.to_string_lossy().into_owned(),
        name: name.clone(),
        description,
        version,
        author,
        homepage: None,
        clrmamepro_header: if clrmamepro_header.is_empty() {
            None
        } else {
            Some(clrmamepro_header.join("\n"))
        },
        entry_count: games.len(),
        rom_count: games.rom_count(),
        parse_warnings: warnings.iter().map(|w| w.to_string()).collect(),
        packing_policy: DatPackingPolicy::Standard,
    };

    Ok(ParseOutcome {
        dat: ParsedDat {
            source,
            games: games.into_games(),
        },
        warnings,
    })
}

fn read_bounded_line(
    reader: &mut BufReader<File>,
    line: &mut Vec<u8>,
    limit: usize,
    path: &Path,
) -> Result<usize, ParseError> {
    let mut total = 0usize;
    loop {
        let chunk = reader.fill_buf().map_err(|error| ParseError::Io {
            path: path.to_path_buf(),
            error,
        })?;
        if chunk.is_empty() {
            break;
        }
        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(chunk.len(), |index| index + 1);
        if line.len().saturating_add(take) > limit {
            return Err(ParseError::DescriptionTooLong {
                length: line.len().saturating_add(take),
                limit,
            });
        }
        line.extend_from_slice(&chunk[..take]);
        reader.consume(take);
        total = total.saturating_add(take);
        if newline.is_some() {
            break;
        }
    }
    Ok(total)
}

/// Extract the content inside `prefix(...)`, stripping the closing `)` if present.
fn extract_inner<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = line[prefix.len()..].trim();
    if rest.is_empty() {
        return None;
    }
    if let Some(inner) = rest.strip_suffix(')') {
        let inner = inner.trim();
        if inner.is_empty() { None } else { Some(inner) }
    } else {
        Some(rest)
    }
}

/// Iterate over key-value pairs in a ClrMamePro attribute string.
/// Keys are alphabetic identifiers; values are either quoted strings or unquoted tokens.
/// Returns whether the whole line was such pairs; false when part of it was skipped.
fn apply_kvs(line: &str, cb: &mut dyn FnMut(&str, &str)) -> bool {
    let mut whole = true;
    let mut pos = 0;
    let bytes = line.as_bytes();

    while pos < bytes.len() {
        // Skip whitespace
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }

        // Read key.
        //
        // Alphanumeric, not alphabetic: every strong-hash key in this format ends
        // in a digit (`md5`, `sha1`, `sha256`). Stopping at the first digit split
        // `md5 <hash>` into the key `md` with the value `5`, left the hash itself
        // starting with a hex digit, and the next iteration discarded it as a
        // non-alphabetic token - so every MD5, SHA-1 and SHA-256 in a ClrMamePro
        // DAT was silently dropped while `crc` came through.
        let key_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_alphanumeric() {
            pos += 1;
        }
        if key_start == pos {
            // Non-alphabetic at start — skip this token
            whole = false;
            while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            continue;
        }
        let key = &line[key_start..pos];

        // Skip whitespace after key
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            whole = false; // a key without a value
            break;
        }

        // Read value (quoted or unquoted)
        let value = if bytes[pos] == b'"' {
            pos += 1; // skip opening quote
            let val_start = pos;
            while pos < bytes.len() && bytes[pos] != b'"' {
                pos += 1;
            }
            let value = &line[val_start..pos];
            if pos < bytes.len() {
                pos += 1; // skip closing quote
            } else {
                whole = false;
            }
            value
        } else {
            let val_start = pos;
            while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b')' {
                pos += 1;
            }
            let value = &line[val_start..pos];
            // Empty, or the start of a nested block.
            whole &= !value.is_empty() && !value.contains('(');
            value
        };

        cb(key, value);
    }
    whole
}

/// What a game line can say about a game without listing a file of it. Read
/// and left out: nothing here changes which files make the game whole.
const GAME_NOTES: [&str; 13] = [
    "category",
    "comment",
    "developer",
    "language",
    "manufacturer",
    "publisher",
    "region",
    "releaseday",
    "releasemonth",
    "releaseyear",
    "serial",
    "version",
    "year",
];

/// Takes one field of a file; false when it was not understood.
#[allow(clippy::too_many_arguments)]
fn apply_rom_kv(
    key: &str,
    value: &str,
    name: &mut Option<String>,
    size: &mut Option<u64>,
    crc: &mut Option<String>,
    md5: &mut Option<String>,
    sha1: &mut Option<String>,
    sha256: &mut Option<String>,
    status: &mut Option<String>,
    merge: &mut Option<String>,
    date: &mut Option<String>,
    loadflag: &mut Option<String>,
    fidelity: &mut CurrentRomFidelity,
) -> bool {
    match key {
        "name" => {
            if value.is_empty() {
                return false;
            }
            *name = Some(value.to_string());
        }
        "size" => {
            let Ok(n) = value.parse::<u64>() else {
                return false;
            };
            *size = Some(n);
        }
        "crc" => {
            let Some(n) = normalise_crc32(value) else {
                return false;
            };
            *crc = Some(n);
        }
        "md5" => {
            let Some(n) = normalise_md5(value) else {
                return false;
            };
            *md5 = Some(n);
        }
        "sha1" => {
            let Some(n) = normalise_sha1(value) else {
                return false;
            };
            *sha1 = Some(n);
        }
        "sha256" => {
            let Some(n) = normalise_sha256(value) else {
                return false;
            };
            *sha256 = Some(n);
        }
        "status" => {
            *status = Some(value.to_string());
        }
        "merge" => {
            *merge = Some(value.to_string());
        }
        "date" => {
            *date = Some(value.to_string());
        }
        "offset" => fidelity.offset = Some(value.to_string()),
        // Raw passthrough only, never interpreted - see `DatRomEntry::loadflag`.
        "loadflag" => {
            *loadflag = Some(value.to_string());
        }
        "value" => fidelity.value = Some(value.to_string()),
        "optional" => fidelity.optional = Some(value.to_string()),
        "bios" => fidelity.bios = Some(value.to_string()),
        "region" => fidelity.region = Some(value.to_string()),
        "serial" => {}
        // `flags`, for one, can say that a dump is bad.
        _ => return false,
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn emit_rom_flush(
    name: &mut Option<String>,
    size: &mut Option<u64>,
    crc: &mut Option<String>,
    md5: &mut Option<String>,
    sha1: &mut Option<String>,
    sha256: &mut Option<String>,
    status: &mut Option<String>,
    merge: &mut Option<String>,
    date: &mut Option<String>,
    loadflag: &mut Option<String>,
    fidelity: &mut CurrentRomFidelity,
    roms: &mut Vec<DatRomEntry>,
    in_rom: &mut bool,
) {
    if !*in_rom {
        return;
    }
    let fidelity = std::mem::take(fidelity);
    if let Some(rom_name) = name.take() {
        roms.push(DatRomEntry {
            name: rom_name,
            size_bytes: size.take(),
            crc32: crc.take(),
            md5: md5.take(),
            sha1: sha1.take(),
            sha256: sha256.take(),
            status: status.take(),
            merge: merge.take(),
            date: date.take(),
            offset: fidelity.offset,
            loadflag: loadflag.take(),
            value: fidelity.value,
            optional: fidelity.optional,
            bios: fidelity.bios,
            region: fidelity.region,
        });
    }
    *in_rom = false;
}

#[allow(clippy::too_many_arguments)]
fn emit_game(
    name: &mut Option<String>,
    desc: &mut Option<String>,
    clone_of: &mut Option<String>,
    fidelity: &mut CurrentGameFidelity,
    unread: &mut bool,
    roms: &mut Vec<DatRomEntry>,
    games: &mut super::EntrySink<'_>,
    limits: &DatLimits,
) -> Result<(), ParseError> {
    let fidelity = std::mem::take(fidelity);
    let unread = std::mem::take(unread);
    if let Some(game_name) = name.take() {
        if games.len() >= limits.max_entries {
            return Err(ParseError::EntryLimitExceeded {
                count: games.len(),
                limit: limits.max_entries,
            });
        }
        games.push(DatGameEntry {
            mame_listxml_schema_version: None,
            name: game_name,
            // ClrMamePro has no `id`/`cloneofid` concept in the subset this
            // parser understands.
            id: None,
            description: desc.take(),
            roms: take_exact(roms),
            clone_of: clone_of.take(),
            rom_of: fidelity.rom_of,
            sample_of: fidelity.sample_of,
            is_bios: fidelity.is_bios,
            // Not read: a game that states it is refused as unread below.
            is_device: None,
            runnable: fidelity.runnable,
            // ClrMamePro has no safely equivalent software-list `supported`
            // field in the subset this parser understands.
            supported: None,
            disks: Vec::new(),
            device_refs: Vec::new(),
            samples: Vec::new(),
            bios_sets: Vec::new(),
            parts: Vec::new(),
            board: None,
            rebuild_to: None,
            year: None,
            manufacturer: None,
            source_file: None,
            comment: None,
            original_metadata: DatOriginalMetadata::default(),
            mame_input: None,
            content_classification: DatContentClassification::unknown(),
            // Fail-closed for set completeness (see
            // `DatGameEntry::unsupported_structure`): any nested block or
            // field this parser did not read, and the game may list more.
            // An entry for one part of a game is marked once all are read.
            unsupported_structure: unread,
        })?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_header_field(
    line: &str,
    name: &mut Option<String>,
    description: &mut Option<String>,
    version: &mut Option<String>,
    author: &mut Option<String>,
    limits: &DatLimits,
    offset: usize,
    line_number: usize,
    warnings: &mut Vec<ParseWarning>,
) {
    let lower = line.to_ascii_lowercase();
    if lower.starts_with("name ") {
        *name = Some(unquote(&line[5..]));
    } else if lower.starts_with("description ") {
        let text = unquote(&line[12..]);
        if text.len() > limits.max_description_length {
            if warnings.len() < limits.max_warnings {
                warnings.push(ParseWarning {
                    byte_offset: Some(offset),
                    line: Some(line_number),
                    column: None,
                    context: String::new(),
                    message: format!(
                        "description truncated from {} to {} bytes",
                        text.len(),
                        limits.max_description_length
                    ),
                    severity: DiagnosticSeverity::Warning,
                    code: "description_truncated",
                });
            }
            *description = Some(text.chars().take(limits.max_description_length).collect());
        } else {
            *description = Some(text);
        }
    } else if lower.starts_with("version ") {
        *version = Some(unquote(&line[8..]));
    } else if lower.starts_with("author ") {
        *author = Some(unquote(&line[7..]));
    }
}

/// Trims a header value and removes one matched pair of surrounding quotes.
///
/// The game and ROM parsers already strip quotes via `apply_kvs`; the header
/// parser did not, so a header read back `"\"Commodore C64 - Games\""` while the
/// games in the same file read back cleanly. Ecosystem detection and every
/// display of the DAT's name inherited the stray quotes.
fn unquote(raw: &str) -> String {
    let trimmed = raw.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(trimmed);
    unquoted.to_string()
}

/// The value of one `key "value"` header line, when `line` carries that key.
fn header_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (candidate, rest) = line.split_once(char::is_whitespace)?;
    candidate.eq_ignore_ascii_case(key).then_some(rest)
}

/// Reads the publisher identity a ClrMamePro header declares.
///
/// DAT-o-MATIC and Redump both publish the same catalogue in ClrMamePro and
/// Logiqx form, with the same `name`, `author`, `homepage` and `url` fields,
/// so the publisher rules are the shared ones in `parsers::mod`: a No-Intro
/// catalogue downloaded in ClrMamePro format must identify as No-Intro the
/// way its XML twin does, or every import that checks the ecosystem refuses
/// it as "not No-Intro". The parser only keeps name/description/version/
/// author as fields; `homepage` and `url` are read from the retained header
/// lines here.
fn detect_clrmamepro_ecosystem(
    name: &Option<String>,
    description: &Option<String>,
    version: &Option<String>,
    author: &Option<String>,
    header: &[String],
) -> DatEcosystem {
    let header_value = |key: &str| {
        header
            .iter()
            .find_map(|line| header_field(line, key))
            .map(unquote)
    };
    let homepage = header_value("homepage");
    let url = header_value("url");
    if let Some(ecosystem) = super::detect_publisher_ecosystem(
        name.as_deref(),
        author.as_deref(),
        description.as_deref(),
        version.as_deref(),
        homepage.as_deref(),
        url.as_deref(),
    ) {
        return ecosystem;
    }

    // TOSEC also brands its `category`/`comment` header lines, which are not
    // standard fields; keep the whole-header check that found them before.
    let header_text = header.join("\n").to_ascii_lowercase();
    if header_text.contains("tosec") {
        return DatEcosystem::Tosec;
    }

    DatEcosystem::GenericClrMamePro
}

#[derive(Default)]
struct CurrentGameFidelity {
    rom_of: Option<String>,
    sample_of: Option<String>,
    is_bios: Option<String>,
    runnable: Option<String>,
}

#[derive(Default)]
struct CurrentRomFidelity {
    offset: Option<String>,
    value: Option<String>,
    optional: Option<String>,
    bios: Option<String>,
    region: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_dat_produces_no_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.dat");
        std::fs::write(&path, "").unwrap();
        let limits = DatLimits::default();
        let result = parse_clrmamepro(&path, limits).unwrap();
        assert_eq!(result.dat.games.len(), 0);
    }

    #[test]
    fn parse_single_game_with_one_rom_multiline() {
        let content = concat!(
            "clrmamepro (\n",
            "\tname Test\n",
            ")\n",
            "game (\n",
            "\tname \"Test Game\"\n",
            "\tdescription \"A test\"\n",
            "\trom ( name test.bin size 1024 crc DEADBEEF )\n",
            ")\n"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.dat");
        std::fs::write(&path, content).unwrap();
        let limits = DatLimits::default();
        let result = parse_clrmamepro(&path, limits).unwrap();
        assert_eq!(result.dat.games.len(), 1);
        assert_eq!(result.dat.games[0].name, "Test Game");
        assert_eq!(result.dat.games[0].roms.len(), 1);
        assert_eq!(result.dat.games[0].roms[0].name, "test.bin");
        assert_eq!(result.dat.games[0].roms[0].size_bytes, Some(1024));
        assert_eq!(result.dat.games[0].roms[0].crc32, Some("deadbeef".into()));
    }

    #[test]
    fn rom_loadflag_is_captured_verbatim() {
        // Never interpreted downstream - just passed through, same as
        // status/merge. See DatRomEntry::loadflag.
        let content = concat!(
            "clrmamepro (\n",
            "\tname Test\n",
            ")\n",
            "game (\n",
            "\tname \"mame-set\"\n",
            "\trom ( name fill.bin size 4 crc AAAAAAAA loadflag fill )\n",
            "\trom ( name cpu.bin size 4 crc BBBBBBBB )\n",
            ")\n"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("loadflag.dat");
        std::fs::write(&path, content).unwrap();
        let limits = DatLimits::default();
        let result = parse_clrmamepro(&path, limits).unwrap();
        let roms = &result.dat.games[0].roms;
        assert_eq!(roms[0].loadflag.as_deref(), Some("fill"));
        assert_eq!(roms[1].loadflag, None);
    }

    fn first_game_is_unread(game: &str) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.dat");
        std::fs::write(
            &path,
            format!("clrmamepro (\n\tname Test\n)\n{game}\ngame (\n\tname Last\n)\n"),
        )
        .unwrap();
        let parsed = parse_clrmamepro(&path, DatLimits::default()).unwrap();
        parsed.dat.games[0].unsupported_structure
    }

    #[test]
    fn a_game_read_completely_is_known_to_list_only_its_files() {
        let rom = "rom ( name \"a (b).bin\" size 4 crc DEADBEEF )";
        for game in [
            format!("game (\n\tname A\n\t{rom}\n)"),
            format!(
                "game (\n\tname \"A (1990)\"\n\tpublisher \"M (UK)\"\n\treleaseyear 1990\n\t{rom}\n\trom ( name c.bin size 4 crc 00000001 serial \"X-1\" )\n)"
            ),
        ] {
            assert!(!first_game_is_unread(&game), "{game}");
        }
    }

    #[test]
    fn a_game_with_anything_not_understood_may_list_more() {
        let rom = "rom ( name a.bin size 4 crc DEADBEEF )";
        for game in [
            format!("game (\n\tname A\n\t{rom}\n\tdisk ( name a sha1 00 )\n)"),
            format!("game (\n\tname A\n\tdisk (\n\t\tname a\n\t)\n\t{rom}\n)"),
            format!("game (\n\tname A\n\tsample knock\n\t{rom}\n)"),
            format!("game (\n\tname A\n\tsomething new\n\t{rom}\n)"),
            format!("game (\n\tname A\n\tpublisher\n\t{rom}\n)"),
            format!("game (\n\tname A\n\tpublisher \"M\n\t{rom}\n)"),
            // Its files on one line with it.
            format!("game ( name A {rom} )"),
            // A file over several lines, and one after it.
            format!("game (\n\tname A\n\trom (\n\t\tname b.bin\n\t\tsize 4\n\t)\n\t{rom}\n)"),
            // Files that say something unknown, twice, wrong or no name.
            "game (\n\tname A\n\trom ( name a.bin size 4 crc DEADBEEF flags baddump )\n)".into(),
            "game (\n\tname A\n\trom ( name a.bin size 4 crc DEADBEEF name b.bin )\n)".into(),
            "game (\n\tname A\n\trom ( name a.bin size 4 crc DEAD )\n)".into(),
            "game (\n\tname A\n\trom ( name a.bin size many crc DEADBEEF )\n)".into(),
            format!("game (\n\tname A\n\trom ( size 4 crc 00000001 )\n\t{rom}\n)"),
            // Never closed.
            format!("game (\n\tname A\n\t{rom}"),
        ] {
            assert!(first_game_is_unread(&game), "{game}");
        }
    }

    #[test]
    fn what_was_not_read_in_one_game_says_nothing_about_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.dat");
        std::fs::write(
            &path,
            "game (\n\tname A\n\tsample knock\n)\ngame (\n\tname B\n\trom ( name b.bin size 4 crc 00000001 )\n)\n",
        )
        .unwrap();
        let games = parse_clrmamepro(&path, DatLimits::default())
            .unwrap()
            .dat
            .games;
        let unread: Vec<bool> = games
            .iter()
            .map(|game| game.unsupported_structure)
            .collect();
        assert_eq!(unread, [true, false]);
    }

    /// DAT-o-MATIC offers every No-Intro catalogue in ClrMamePro form with
    /// the same header fields as the XML. It must identify as No-Intro, or
    /// every import that checks the ecosystem refuses it as "not No-Intro".
    #[test]
    fn no_intro_clrmamepro_header_identifies_as_no_intro() {
        let dir = tempfile::tempdir().unwrap();
        for (name, header) in [
            (
                "official.dat",
                "\tname \"Nintendo - Game Boy Color\"\n\tdescription \"Nintendo - Game Boy Color\"\n\tversion 20261001-000000\n\tauthor \"No-Intro\"\n\thomepage \"No-Intro\"\n\turl \"https://www.no-intro.org\"\n",
            ),
            (
                "homepage-url-only.dat",
                "\tname \"Nintendo - Game Boy Color\"\n\thomepage \"No-Intro\"\n\turl \"http://www.no-intro.org/\"\n",
            ),
            (
                "legacy-author.dat",
                "\tname \"Nintendo - Game Boy Color\"\n\tauthor \"No-Intro Team\"\n",
            ),
        ] {
            let path = dir.path().join(name);
            std::fs::write(
                &path,
                format!(
                    "clrmamepro (\n{header})\n\ngame (\n\tname \"Fixture (USA)\"\n\trom ( name \"Fixture (USA).gbc\" size 5 crc 3610a686 )\n)\n"
                ),
            )
            .unwrap();
            let result = parse_clrmamepro(&path, DatLimits::default()).unwrap();
            assert_eq!(result.dat.source.ecosystem, DatEcosystem::NoIntro, "{name}");
            assert_eq!(
                result.dat.source.name.as_deref(),
                Some("Nintendo - Game Boy Color")
            );
        }
    }

    #[test]
    fn redump_clrmamepro_header_identifies_as_redump() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("redump.dat");
        std::fs::write(
            &path,
            "clrmamepro (\n\tname \"Sony - PlayStation\"\n\tdescription \"Sony - PlayStation - Discs\"\n\tauthor \"redump.org\"\n\thomepage \"redump.org\"\n\turl \"http://redump.org/\"\n)\n",
        )
        .unwrap();
        let result = parse_clrmamepro(&path, DatLimits::default()).unwrap();
        assert_eq!(result.dat.source.ecosystem, DatEcosystem::Redump);
    }

    #[test]
    fn a_clrmamepro_header_naming_no_publisher_stays_generic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("generic.dat");
        std::fs::write(
            &path,
            "clrmamepro (\n\tname \"My Collection\"\n\tauthor \"me\"\n\thomepage \"https://example.org\"\n)\n",
        )
        .unwrap();
        let result = parse_clrmamepro(&path, DatLimits::default()).unwrap();
        assert_eq!(result.dat.source.ecosystem, DatEcosystem::GenericClrMamePro);
    }

    #[test]
    fn tosec_ecosystem_detected_in_header() {
        let content = "clrmamepro (\n\tname TOSEC (2024-01-01)\n)\n";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tosec.dat");
        std::fs::write(&path, content).unwrap();
        let limits = DatLimits::default();
        let result = parse_clrmamepro(&path, limits).unwrap();
        assert_eq!(result.dat.source.ecosystem, DatEcosystem::Tosec);
    }

    #[test]
    fn legacy_windows_1252_catalogue_text_preserves_checksums_and_warns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.dat");
        let mut bytes = b"clrmamepro (\n\tname Legacy\n)\ngame (\n\tname \"M".to_vec();
        bytes.push(0xfc); // Windows-1252 'ü', not valid standalone UTF-8.
        bytes.extend_from_slice(
            b"nchen\"\n\trom ( name game.lha size 4 crc DEADBEEF md5 00000000000000000000000000000001 sha1 0000000000000000000000000000000000000001 )\n)\n",
        );
        std::fs::write(&path, bytes).unwrap();

        let result = parse_clrmamepro(&path, DatLimits::default()).unwrap();
        assert_eq!(result.dat.games[0].name, "München");
        assert_eq!(
            result.dat.games[0].roms[0].sha1.as_deref(),
            Some("0000000000000000000000000000000000000001")
        );
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.code == "legacy_windows_1252"),
            "legacy decoding must be visible, never silent"
        );
    }

    #[test]
    fn multiple_roms_per_game() {
        let content = concat!(
            "clrmamepro (\n",
            "\tname Test\n",
            ")\n",
            "game (\n",
            "\tname \"Multi-ROM Game\"\n",
            "\trom ( name rom1.bin size 100 crc AAAAAAAA )\n",
            "\trom ( name rom2.bin size 200 crc BBBBBBBB )\n",
            "\trom ( name rom3.bin size 300 crc CCCCCCCC )\n",
            ")\n"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("multi.dat");
        std::fs::write(&path, content).unwrap();
        let limits = DatLimits::default();
        let result = parse_clrmamepro(&path, limits).unwrap();
        assert_eq!(result.dat.games.len(), 1);
        assert_eq!(result.dat.games[0].roms.len(), 3);
    }

    #[test]
    fn cloneof_and_romof_are_preserved_separately() {
        let content = concat!(
            "clrmamepro (\n",
            "\tname Test\n",
            ")\n",
            "game (\n",
            "\tname \"Parent Game\"\n",
            "\trom ( name parent.bin size 100 crc AAAAAAAA )\n",
            ")\n",
            "game (\n",
            "\tname \"Clone Game\"\n",
            "\tcloneof \"Parent Game\"\n",
            "\trom ( name clone.bin size 100 crc BBBBBBBB )\n",
            ")\n",
            "game (\n",
            "\tname \"ROM Clone Game\"\n",
            "\tromof \"Parent Game\"\n",
            "\trom ( name romclone.bin size 100 crc CCCCCCCC )\n",
            ")\n"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clone.dat");
        std::fs::write(&path, content).unwrap();
        let limits = DatLimits::default();
        let result = parse_clrmamepro(&path, limits).unwrap();
        assert_eq!(result.dat.games.len(), 3);
        assert_eq!(result.dat.games[0].clone_of, None);
        assert_eq!(result.dat.games[1].clone_of.as_deref(), Some("Parent Game"));
        assert_eq!(result.dat.games[2].clone_of, None);
        assert_eq!(result.dat.games[2].rom_of.as_deref(), Some("Parent Game"));
    }

    #[test]
    fn apply_kvs_single_line_rom() {
        let mut name = None;
        let mut size = None;
        let mut crc = None;
        let mut md5 = None;
        let mut sha1 = None;
        let mut sha256 = None;
        let mut status = None;
        let mut merge = None;
        let mut date = None;
        let mut loadflag = None;
        let mut fidelity = CurrentRomFidelity::default();
        apply_kvs("name test.bin size 1024 crc DEADBEEF", &mut |k, v| {
            apply_rom_kv(
                k,
                v,
                &mut name,
                &mut size,
                &mut crc,
                &mut md5,
                &mut sha1,
                &mut sha256,
                &mut status,
                &mut merge,
                &mut date,
                &mut loadflag,
                &mut fidelity,
            );
        });
        assert_eq!(name, Some("test.bin".into()));
        assert_eq!(size, Some(1024));
        assert_eq!(crc, Some("deadbeef".into()));
    }

    #[test]
    fn apply_kvs_quoted_values() {
        let mut name = None;
        let mut size = None;
        let mut crc = None;
        let mut md5 = None;
        let mut sha1 = None;
        let mut sha256 = None;
        let mut status = None;
        let mut merge = None;
        let mut date = None;
        let mut loadflag = None;
        let mut fidelity = CurrentRomFidelity::default();
        apply_kvs(
            "name \"Super Mario (World)\" size 4096 crc ABCD1234",
            &mut |k, v| {
                apply_rom_kv(
                    k,
                    v,
                    &mut name,
                    &mut size,
                    &mut crc,
                    &mut md5,
                    &mut sha1,
                    &mut sha256,
                    &mut status,
                    &mut merge,
                    &mut date,
                    &mut loadflag,
                    &mut fidelity,
                );
            },
        );
        assert_eq!(name, Some("Super Mario (World)".into()));
        assert_eq!(size, Some(4096));
        assert_eq!(crc, Some("abcd1234".into()));
    }

    #[test]
    fn supported_game_and_rom_fidelity_fields_are_preserved_without_leakage() {
        let content = concat!(
            "clrmamepro (\n",
            "\tname Test\n",
            ")\n",
            "game (\n",
            "\tname detailed\n",
            "\tcloneof clone-parent\n",
            "\tromof rom-parent\n",
            "\tsampleof samples\n",
            "\tisbios yes\n",
            "\trunnable no\n",
            "\trom ( name detailed.bin size 4 crc AAAAAAAA offset 1000 loadflag reload value ff optional yes bios us region maincpu )\n",
            "\trom ( name ordinary.bin size 4 crc BBBBBBBB )\n",
            ")\n",
            "game (\n",
            "\tname ordinary\n",
            "\trom ( name final.bin size 4 crc CCCCCCCC )\n",
            ")\n"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fidelity.dat");
        std::fs::write(&path, content).unwrap();
        let result = parse_clrmamepro(&path, DatLimits::default()).unwrap();

        let detailed = &result.dat.games[0];
        assert_eq!(detailed.clone_of.as_deref(), Some("clone-parent"));
        assert_eq!(detailed.rom_of.as_deref(), Some("rom-parent"));
        assert_eq!(detailed.sample_of.as_deref(), Some("samples"));
        assert_eq!(detailed.is_bios.as_deref(), Some("yes"));
        assert_eq!(detailed.runnable.as_deref(), Some("no"));
        let rom = &detailed.roms[0];
        assert_eq!(rom.offset.as_deref(), Some("1000"));
        assert_eq!(rom.loadflag.as_deref(), Some("reload"));
        assert_eq!(rom.value.as_deref(), Some("ff"));
        assert_eq!(rom.optional.as_deref(), Some("yes"));
        assert_eq!(rom.bios.as_deref(), Some("us"));
        assert_eq!(rom.region.as_deref(), Some("maincpu"));
        assert_eq!(detailed.roms[1].offset, None);
        assert_eq!(detailed.roms[1].optional, None);
        assert!(!detailed.unsupported_structure);

        let ordinary = &result.dat.games[1];
        assert_eq!(ordinary.rom_of, None);
        assert_eq!(ordinary.sample_of, None);
        assert_eq!(ordinary.is_bios, None);
        assert_eq!(ordinary.runnable, None);
        assert!(!ordinary.unsupported_structure);
    }

    #[test]
    fn ten_thousand_game_catalogue_streams_and_preserves_order() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large-tosec.dat");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(file, "clrmamepro (\n\tname Synthetic\n)").unwrap();
        for index in 0..10_000 {
            writeln!(
                file,
                "game (\n\tname \"Game {index}\"\n\trom ( name \"rom-{index}.bin\" size 4 crc {index:08X} )\n\trom ( name \"extra-{index}.bin\" size 8 md5 {index:032X} )\n)"
            )
            .unwrap();
        }
        let result = parse_clrmamepro(&path, DatLimits::default()).unwrap();
        assert_eq!(result.dat.games.len(), 10_000);
        assert_eq!(result.dat.games[0].name, "Game 0");
        assert_eq!(result.dat.games[9_999].name, "Game 9999");
        assert_eq!(result.dat.games[9_999].roms.len(), 2);
    }

    #[test]
    fn unterminated_tail_is_refused_instead_of_returning_partial_catalogue() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("truncated.dat");
        std::fs::write(
            &path,
            "clrmamepro (\n\tname Broken\n)\ngame (\n\tname \"Incomplete\"\n\trom ( name bad.bin size 4 crc DEADBEEF )\n",
        )
        .unwrap();
        let error = parse_clrmamepro(&path, DatLimits::default()).unwrap_err();
        assert!(matches!(error, ParseError::MalformedXml { .. }));
    }
}

/// Moves a game's ROMs out of the parser's scratch vector without carrying its
/// spare capacity into the retained catalogue. A fresh `Vec` reserves four
/// slots on the first push, which for the usual one-ROM game kept three
/// unused `DatRomEntry`-sized slots per game alive for the whole catalogue.
fn take_exact(roms: &mut Vec<DatRomEntry>) -> Vec<DatRomEntry> {
    let mut taken = std::mem::take(roms);
    taken.shrink_to_fit();
    taken
}
