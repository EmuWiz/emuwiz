//! Memory writes a discovery asks Explore to apply (B1, agreed with
//! ROSETTA): the same shape as the Cheat Finder's typed export. Explore turns
//! them into RetroArch "set to value" cheat entries (handler 1, written every
//! frame while on) with the Finder's own cheat-file renderer, so there is one
//! way to write them.
//!
//! Only what was verified in a real RetroArch is accepted (BigBrain,
//! 2026-12-17): the NES cores (address = offset into the 2 KB CPU RAM) and
//! Gambatte (address = offset into the 8 KB Game Boy work RAM). Every
//! other core stays without memory support; nothing is guessed.

use serde::Deserialize;

use crate::cheat_finder::native_export::{ChtWrite, entry_text_in};

const MAX_WRITES: usize = 33;

/// One write, as in `CheatExport.memory`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchMemory {
    pub region: String,
    pub address: u32,
    /// `u8`, `u16le`, `u16be`, `u32le` or `u32be`.
    pub ty: String,
    pub value: u32,
    /// `freeze` or `set-once`.
    pub kind: String,
}

fn ram_size(core: &str) -> Option<u32> {
    match core {
        "fceumm_libretro" | "mesen_libretro" => Some(0x800),
        "gambatte_libretro" => Some(0x2000),
        _ => None,
    }
}

fn shape(ty: &str) -> Option<(u8, bool, u32)> {
    // RetroArch's size code (3/4/5 = 8/16/32-bit), big-endian flag, bytes.
    match ty {
        "u8" => Some((3, false, 1)),
        "u16le" => Some((4, false, 2)),
        "u16be" => Some((4, true, 2)),
        "u32le" => Some((5, false, 4)),
        "u32be" => Some((5, true, 4)),
        _ => None,
    }
}

/// `Ok(())`: Explore can apply these writes with no manual step. `Err`: the
/// plain reason it cannot.
pub fn memory_support(core: &str, writes: &[LaunchMemory]) -> Result<(), String> {
    let Some(ram) = ram_size(core) else {
        return Err(
            "Explore cannot apply memory changes on this emulator core yet; use the written steps."
                .into(),
        );
    };
    if writes.is_empty() {
        return Err("This discovery has no memory changes.".into());
    }
    if writes.len() > MAX_WRITES {
        return Err("This discovery makes too many memory changes.".into());
    }
    for w in writes {
        if w.region != "ram" {
            return Err(
                "A memory change is not in the game's main memory, which Explore cannot reach yet."
                    .into(),
            );
        }
        if w.kind != "freeze" {
            return Err(
                "Explore keeps a value set while the game runs; a change that must be written only once is not supported yet."
                    .into(),
            );
        }
        let Some((_, _, bytes)) = shape(&w.ty) else {
            return Err("A memory change uses a value type Explore does not support yet.".into());
        };
        if w.address.checked_add(bytes).is_none_or(|end| end > ram) {
            return Err("A memory change is outside the game's memory.".into());
        }
        let max = if bytes == 4 {
            u32::MAX
        } else {
            (1u32 << (bytes * 8)) - 1
        };
        if w.value > max {
            return Err("A memory change has a value too big for its size.".into());
        }
    }
    Ok(())
}

/// The RetroArch cheat file for these writes, every entry switched `enabled`.
pub fn cht_text(
    core: &str,
    description: &str,
    writes: &[LaunchMemory],
    enabled: bool,
) -> Result<String, String> {
    memory_support(core, writes)?;
    let plain = !description.is_empty()
        && description.len() <= 120
        && description
            .chars()
            .all(|c| c.is_ascii_graphic() || c == ' ')
        && !description.contains('"');
    if !plain {
        return Err("The cheat's name is not plain text.".into());
    }
    let mut out = format!("cheats = {}\n\n", writes.len());
    for (i, w) in writes.iter().enumerate() {
        let (size, big_endian, _) = shape(&w.ty).ok_or("unsupported value type")?;
        let name = if writes.len() == 1 {
            description.to_string()
        } else {
            format!("{description} ({}/{})", i + 1, writes.len())
        };
        let entry = ChtWrite {
            address: w.address,
            size,
            big_endian,
            value: w.value,
        };
        out.push_str(&entry_text_in(i, &name, &entry, enabled));
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(address: u32, ty: &str, value: u32, kind: &str) -> LaunchMemory {
        LaunchMemory {
            region: "ram".into(),
            address,
            ty: ty.into(),
            value,
            kind: kind.into(),
        }
    }

    #[test]
    fn nes_and_game_boy_freeze_writes_are_supported() {
        let one = [w(0x075a, "u8", 99, "freeze")];
        assert_eq!(memory_support("mesen_libretro", &one), Ok(()));
        assert_eq!(memory_support("fceumm_libretro", &one), Ok(()));
        assert_eq!(
            memory_support("gambatte_libretro", &[w(0x0f00, "u16be", 0x1234, "freeze")]),
            Ok(())
        );
    }

    #[test]
    fn everything_not_verified_is_refused_with_a_plain_reason() {
        let one = [w(1, "u8", 1, "freeze")];
        for core in [
            "genesis_plus_gx_libretro",
            "snes9x_libretro",
            "mgba_libretro",
        ] {
            assert!(
                memory_support(core, &one)
                    .unwrap_err()
                    .contains("this emulator core")
            );
        }
        let e = |writes: &[LaunchMemory]| memory_support("mesen_libretro", writes).unwrap_err();
        assert!(e(&[w(1, "u8", 1, "set-once")]).contains("only once"));
        assert!(e(&[w(0x7ff, "u16le", 1, "freeze")]).contains("outside"));
        assert!(e(&[w(0x800, "u8", 1, "freeze")]).contains("outside"));
        assert!(e(&[w(1, "u8", 256, "freeze")]).contains("too big"));
        assert!(e(&[w(1, "f32", 1, "freeze")]).contains("type"));
        assert!(e(&[]).contains("no memory"));
        let mut other = w(1, "u8", 1, "freeze");
        other.region = "rom".into();
        assert!(e(&[other]).contains("main memory"));
    }

    #[test]
    fn the_cheat_file_is_handler_one_enabled_with_size_and_order() {
        let text = cht_text(
            "mesen_libretro",
            "99 lives",
            &[
                w(0x075a, "u8", 99, "freeze"),
                w(0x10, "u16be", 0x1234, "freeze"),
            ],
            true,
        )
        .unwrap();
        assert!(text.starts_with("cheats = 2\n"));
        assert!(text.contains("cheat0_desc = \"99 lives (1/2)\""));
        assert!(text.contains("cheat0_enable = \"true\""));
        assert!(text.contains("cheat0_handler = \"1\""));
        assert!(text.contains("cheat0_address = \"1882\""));
        assert!(text.contains("cheat1_memory_search_size = \"4\""));
        assert!(text.contains("cheat1_big_endian = \"true\""));
        let off = cht_text("mesen_libretro", "x", &[w(1, "u8", 1, "freeze")], false).unwrap();
        assert!(off.contains("cheat0_enable = \"false\""));
    }

    #[test]
    fn the_field_reads_from_json_and_an_unknown_field_is_refused() {
        let ok = r#"{"region":"ram","address":1,"ty":"u8","value":2,"kind":"freeze"}"#;
        assert!(serde_json::from_str::<LaunchMemory>(ok).is_ok());
        let bad = r#"{"region":"ram","address":1,"ty":"u8","value":2,"kind":"freeze","x":1}"#;
        assert!(serde_json::from_str::<LaunchMemory>(bad).is_err());
    }
}
