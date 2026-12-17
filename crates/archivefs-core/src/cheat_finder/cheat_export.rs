//! B1: the typed export of one verified cheat, for the Museum importer
//! (agreed with ROSETTA, `CheatExport` version 1).
//!
//! Pure and read-only: it joins a saved cheat with what only the caller
//! knows (the library's catalogue hash, the emulator, the words for the
//! card, the control/code run) and refuses anything that is not honestly a
//! verified, memory-write-only cheat. Only stage 3 (the person saw the game
//! change) can become an exhibit; stages 1 and 2 stay leads.

use serde::{Deserialize, Serialize};

use super::cheat_store::{MAX_OPS, SavedCheat, Stage, type_width};

pub const VERSION: u32 = 1;
const MAX_TEXT: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryWrite {
    pub region: String,
    pub address: u32,
    pub ty: String,
    pub value: u32,
    /// `set-once` or `freeze`.
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedWith {
    pub script: String,
    pub control_png: String,
    pub code_png: String,
    pub core_sha256: String,
    pub at: u64,
}

/// What the library and the card know, not the saved cheat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// The catalogue list's name, e.g. "Nintendo - Nintendo 64".
    pub system: String,
    pub game: String,
    pub revision: String,
    /// Catalogue form: NES after the 16-byte header, N64 in z64 order.
    pub rom_sha1: String,
    /// Only when the game is a member of a zip.
    pub rom_member_sha1: Option<String>,
    pub core: String,
    pub emulator: String,
    pub short_title: String,
    pub unlocks: String,
    pub steps: Vec<String>,
    /// "power-on", "after-boot" and the like.
    pub code_applied: String,
    pub restore: String,
    /// "developer-menu", "level-select", "unused-level" or "cheat-effect".
    pub category: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheatExport {
    pub version: u32,
    pub stage: u8,
    pub system: String,
    pub game: String,
    pub revision: String,
    pub rom_sha1: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rom_member_sha1: Option<String>,
    pub core: String,
    pub core_sha256: String,
    pub emulator: String,
    /// Always empty here: a saved cheat is memory writes only.
    pub code: String,
    pub memory: Vec<MemoryWrite>,
    pub short_title: String,
    pub unlocks: String,
    pub steps: Vec<String>,
    pub code_applied: String,
    pub restore: String,
    pub category: String,
    pub verified_with: VerifiedWith,
}

/// Why a cheat cannot be exported, in words the page can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NotVerified,
    NoMemoryWrites,
    TooManyWrites,
    UnsupportedType(String),
    BadHash(&'static str),
    CoreMismatch,
    Pictures,
    Text(&'static str),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotVerified => write!(
                f,
                "Only a cheat you saw working in the game can be shared; this one has not been confirmed yet."
            ),
            Self::NoMemoryWrites => write!(f, "This cheat changes nothing in the game's memory."),
            Self::TooManyWrites => write!(f, "This cheat makes too many changes to share."),
            Self::UnsupportedType(t) => write!(
                f,
                "This cheat uses a value type ({t}) that cannot be shared as an exhibit yet."
            ),
            Self::BadHash(what) => write!(f, "The {what} is missing or not a full fingerprint."),
            Self::CoreMismatch => write!(
                f,
                "The test run used a different emulator build than the one the cheat was saved with."
            ),
            Self::Pictures => write!(
                f,
                "Both pictures (without the cheat, with the cheat) are needed, as two different files."
            ),
            Self::Text(what) => write!(f, "The {what} is empty or too long."),
        }
    }
}

fn full_hex(h: &str, len: usize) -> bool {
    h.len() == len && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn bare_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 100 && !n.contains(['/', '\\', '\0']) && n != "." && n != ".."
}

fn plain(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_TEXT && !text.contains(['\0', '\r'])
}

/// The export of one verified cheat, or why it cannot be one.
pub fn export(
    cheat: &SavedCheat,
    ctx: &Context,
    run: &VerifiedWith,
) -> Result<CheatExport, Refusal> {
    if cheat.stage != Stage::BehaviourVerified {
        return Err(Refusal::NotVerified);
    }
    if !full_hex(&cheat.core_sha256, 64) {
        return Err(Refusal::BadHash("emulator build fingerprint"));
    }
    if !full_hex(&ctx.rom_sha1, 40) {
        return Err(Refusal::BadHash("game fingerprint"));
    }
    if let Some(member) = &ctx.rom_member_sha1
        && !full_hex(member, 40)
    {
        return Err(Refusal::BadHash("game file fingerprint inside the archive"));
    }
    if run.core_sha256 != cheat.core_sha256 {
        return Err(Refusal::CoreMismatch);
    }
    if !bare_name(&run.control_png)
        || !bare_name(&run.code_png)
        || run.control_png == run.code_png
        || !bare_name(&run.script)
    {
        return Err(Refusal::Pictures);
    }
    for (what, text) in [
        ("game name", &ctx.game),
        ("system name", &ctx.system),
        ("title", &ctx.short_title),
        ("effect", &ctx.unlocks),
        ("restore note", &ctx.restore),
        ("when to switch it on", &ctx.code_applied),
        ("category", &ctx.category),
        ("emulator", &ctx.emulator),
        ("core", &ctx.core),
    ] {
        if !plain(text) {
            return Err(Refusal::Text(what));
        }
    }
    if ctx.steps.is_empty() || ctx.steps.iter().any(|s| !plain(s)) {
        return Err(Refusal::Text("steps"));
    }

    let mut memory = vec![MemoryWrite {
        region: cheat.region.clone(),
        address: cheat.address,
        ty: cheat.ty.clone(),
        value: cheat.value,
        kind: cheat.kind.clone(),
    }];
    memory.extend(cheat.more.iter().map(|op| MemoryWrite {
        region: cheat.region.clone(),
        address: op.address,
        ty: op.ty.clone(),
        value: op.value,
        kind: cheat.kind.clone(),
    }));
    if memory.len() > MAX_OPS + 1 {
        return Err(Refusal::TooManyWrites);
    }
    for write in &memory {
        if type_width(&write.ty).is_none() {
            return Err(Refusal::UnsupportedType(write.ty.clone()));
        }
    }
    Ok(CheatExport {
        version: VERSION,
        stage: 3,
        system: ctx.system.clone(),
        game: ctx.game.clone(),
        revision: ctx.revision.clone(),
        rom_sha1: ctx.rom_sha1.clone(),
        rom_member_sha1: ctx.rom_member_sha1.clone(),
        core: ctx.core.clone(),
        core_sha256: cheat.core_sha256.clone(),
        emulator: ctx.emulator.clone(),
        code: String::new(),
        memory,
        short_title: ctx.short_title.clone(),
        unlocks: ctx.unlocks.clone(),
        steps: ctx.steps.clone(),
        code_applied: ctx.code_applied.clone(),
        restore: ctx.restore.clone(),
        category: ctx.category.clone(),
        verified_with: run.clone(),
    })
}

/// The export as the JSON the importer reads.
pub fn to_json(export: &CheatExport) -> String {
    serde_json::to_string_pretty(export).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cheat_finder::cheat_store::{KIND_SET_ONCE, Op};

    fn cheat() -> SavedCheat {
        SavedCheat {
            id: "0".repeat(32),
            name: "Lives".into(),
            description: String::new(),
            stage: Stage::BehaviourVerified,
            evidence: "lives went to 99".into(),
            profile: "p".into(),
            region: "ram".into(),
            address: 0x075a,
            ty: "u8".into(),
            value: 99,
            kind: KIND_SET_ONCE.into(),
            enabled: false,
            core_sha256: "a".repeat(64),
            saved_at: 1,
            carried: None,
            also_verified: vec![],
            more: vec![],
        }
    }

    fn ctx() -> Context {
        Context {
            system: "Nintendo - Nintendo Entertainment System".into(),
            game: "Super Mario Bros.".into(),
            revision: "Rev 0".into(),
            rom_sha1: "b".repeat(40),
            rom_member_sha1: None,
            core: "mesen_libretro".into(),
            emulator: "RetroArch 1.22.2".into(),
            short_title: "99 lives".into(),
            unlocks: "Start with 99 lives.".into(),
            steps: vec!["Start a game".into(), "Switch the cheat on".into()],
            code_applied: "after-boot".into(),
            restore: "Turn the cheat off and restart the game.".into(),
            category: "cheat-effect".into(),
        }
    }

    fn run() -> VerifiedWith {
        VerifiedWith {
            script: "run.json".into(),
            control_png: "baseline-without-code.png".into(),
            code_png: "screenshot.png".into(),
            core_sha256: "a".repeat(64),
            at: 2,
        }
    }

    #[test]
    fn a_verified_cheat_exports_with_its_memory_writes_and_no_code_string() {
        let mut c = cheat();
        c.more.push(Op {
            address: 0x075b,
            ty: "u16be".into(),
            value: 1,
        });
        let e = export(&c, &ctx(), &run()).unwrap();
        assert_eq!((e.version, e.stage), (1, 3));
        assert_eq!(e.memory.len(), 2);
        assert!(e.code.is_empty());
        assert_eq!(e.memory[1].ty, "u16be");
        // Round trip through the JSON the importer reads.
        let back: CheatExport = serde_json::from_str(&to_json(&e)).unwrap();
        assert_eq!(back, e);
        assert!(!to_json(&e).contains("rom_member_sha1"));
    }

    #[test]
    fn a_lead_is_never_exported() {
        for stage in [Stage::Imported, Stage::WriteTested] {
            let mut c = cheat();
            c.stage = stage;
            assert_eq!(export(&c, &ctx(), &run()), Err(Refusal::NotVerified));
        }
    }

    #[test]
    fn the_run_must_be_on_the_same_build_with_two_different_pictures() {
        let mut r = run();
        r.core_sha256 = "c".repeat(64);
        assert_eq!(export(&cheat(), &ctx(), &r), Err(Refusal::CoreMismatch));
        let mut r = run();
        r.code_png = r.control_png.clone();
        assert_eq!(export(&cheat(), &ctx(), &r), Err(Refusal::Pictures));
        let mut r = run();
        r.code_png = "../x.png".into();
        assert_eq!(export(&cheat(), &ctx(), &r), Err(Refusal::Pictures));
    }

    #[test]
    fn hashes_must_be_full_and_a_zip_member_hash_is_carried() {
        let mut x = ctx();
        x.rom_sha1 = "abc".into();
        assert!(matches!(
            export(&cheat(), &x, &run()),
            Err(Refusal::BadHash(_))
        ));
        let mut x = ctx();
        x.rom_member_sha1 = Some("d".repeat(40));
        assert_eq!(
            export(&cheat(), &x, &run()).unwrap().rom_member_sha1,
            Some("d".repeat(40))
        );
    }

    #[test]
    fn an_unknown_value_type_or_empty_words_are_refused_plainly() {
        let mut c = cheat();
        c.ty = "f32".into();
        assert!(matches!(
            export(&c, &ctx(), &run()),
            Err(Refusal::UnsupportedType(_))
        ));
        let mut x = ctx();
        x.steps.clear();
        assert_eq!(export(&cheat(), &x, &run()), Err(Refusal::Text("steps")));
        assert!(Refusal::NotVerified.to_string().contains("saw working"));
    }
}
