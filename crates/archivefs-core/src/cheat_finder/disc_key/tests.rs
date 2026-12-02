use super::*;

fn facts(list: &[(IdentityKind, &str)]) -> impl Fn(IdentityKind) -> Option<String> {
    let list: Vec<(IdentityKind, String)> = list.iter().map(|(k, v)| (*k, v.to_string())).collect();
    move |kind| {
        list.iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, v)| v.clone())
    }
}

#[test]
fn each_platform_keys_by_its_own_facts_and_revision() {
    let k = |system, f: &[(IdentityKind, &str)]| from_facts(system, &facts(f)).map(|k| k.canonical);
    let rev =
        |system, f: &[(IdentityKind, &str)]| from_facts(system, &facts(f)).map(|k| k.revision);
    let known = |r: &str| Some(Revision::Known(r.to_string()));
    assert_eq!(
        k("ps1", &[(IdentityKind::Ps1Serial, "SLUS-00594")]).unwrap(),
        "disc:ps1|SLUS-00594"
    );
    assert_eq!(
        k(
            "ps2",
            &[
                (IdentityKind::Ps2Serial, "SCUS-97472"),
                (IdentityKind::Pcsx2ExecutableCrc, "a1b2c3d4")
            ]
        )
        .unwrap(),
        "disc:ps2|SCUS-97472",
        "the revision is not part of the key"
    );
    assert_eq!(
        rev(
            "ps2",
            &[
                (IdentityKind::Ps2Serial, "SCUS-97472"),
                (IdentityKind::Pcsx2ExecutableCrc, "a1b2c3d4")
            ]
        ),
        known("elf-crc=A1B2C3D4")
    );
    // PS1: the boot executable's CRC is the revision; without it the
    // revision is uncertain (None), never guessed.
    let ps1 = [
        (IdentityKind::Ps1Serial, "SLUS-00594"),
        (IdentityKind::Ps1BootExecutableCrc32, "0badf00d"),
    ];
    assert_eq!(k("ps1", &ps1).unwrap(), "disc:ps1|SLUS-00594");
    assert_eq!(rev("ps1", &ps1), known("exe-crc32=0badf00d"));
    assert_eq!(rev("ps1", &ps1[..1]), Some(Revision::Unreadable));
    // PSP and Dreamcast have no revision evidence: the rule does not apply,
    // so their cheats are never locked as candidates for want of one.
    let psp = rev("psp", &[(IdentityKind::PspDiscId, "NPUJ00001")]).unwrap();
    assert_eq!(
        (psp.clone(), psp.as_rule()),
        (Revision::NotApplicable, None)
    );
    assert_eq!(
        rev(
            "dreamcast",
            &[(IdentityKind::DreamcastProductCode, "T-1234N")]
        ),
        Some(Revision::NotApplicable)
    );
    assert_eq!(Revision::Unreadable.as_rule(), Some(None));
    assert_eq!(
        k("ps2", &[(IdentityKind::Ps2Serial, "SCUS-97472")]).unwrap(),
        "disc:ps2|SCUS-97472"
    );
    assert_eq!(
        k("psp", &[(IdentityKind::PspDiscId, "NPUJ00001")]).unwrap(),
        "disc:psp|NPUJ00001"
    );
    assert_eq!(
        k(
            "dreamcast",
            &[(IdentityKind::DreamcastProductCode, "T-1234N")]
        )
        .unwrap(),
        "disc:dreamcast|T-1234N"
    );
    let gc = [
        (IdentityKind::DolphinGameId, "GSDE52"),
        (IdentityKind::DolphinDiscNumber, "0"),
        (IdentityKind::DolphinRevision, "1"),
    ];
    assert_eq!(k("gamecube", &gc).unwrap(), "disc:gamecube|GSDE52|disc=0");
    assert_eq!(rev("gamecube", &gc), known("rev=1"));
    // Without a readable revision: the same key, revision uncertain.
    assert_eq!(
        k("gamecube", &gc[..2]).unwrap(),
        "disc:gamecube|GSDE52|disc=0"
    );
    assert_eq!(rev("gamecube", &gc[..2]), Some(Revision::Unreadable));
    // A GameCube key needs its disc number: never guessed.
    assert_eq!(k("gamecube", &[gc[0], gc[2]]), None);
    // Another platform's fact never keys this one.
    assert_eq!(k("ps1", &[(IdentityKind::Ps2Serial, "SLUS-20001")]), None);
    assert_eq!(
        k("nintendo_64", &[(IdentityKind::Ps1Serial, "SLUS-00594")]),
        None
    );
}

#[test]
fn odd_values_are_refused_not_keyed() {
    for bad in ["", "   ", "A|B", "SLUS 00594", "SLUS\n1", &"X".repeat(33)] {
        assert_eq!(
            from_facts("ps1", &facts(&[(IdentityKind::Ps1Serial, bad)])),
            None,
            "{bad:?}"
        );
    }
}

#[test]
fn the_key_is_the_sha256_of_the_canonical_text() {
    let k = DiscKey {
        canonical: "disc:ps1|SLUS-00594".into(),
        how: String::new(),
        revision: Revision::Known("exe-crc32=0badf00d".into()),
    };
    let want: [u8; 32] = Sha256::digest(b"disc:ps1|SLUS-00594").into();
    assert_eq!(k.sha256(), want);
}

#[test]
fn unreadable_discs_and_other_machines_are_refused() {
    let d = tempfile::tempdir().unwrap();
    let iso = d.path().join("game.iso");
    std::fs::write(&iso, vec![0u8; 64 * 1024]).unwrap();
    assert!(identify(&iso, "ps1").is_err());
    assert!(
        identify(&iso, "nintendo_64")
            .unwrap_err()
            .contains("not a disc machine")
    );
    // A CHD without readable disc identity gets no disc key (the caller
    // falls back to the file fingerprint), never one from its header.
    let chd = d.path().join("game.chd");
    std::fs::write(&chd, b"not a CHD").unwrap();
    assert!(
        identify(&chd, "ps2")
            .unwrap_err()
            .contains("could not be read")
    );
    assert_eq!(platform_hint("dreamcast"), Some("dreamcast"));
    assert_eq!(platform_hint("nds"), None);
}
