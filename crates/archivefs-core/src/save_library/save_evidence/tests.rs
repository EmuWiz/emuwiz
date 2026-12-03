use super::*;

/// The Save Editor's own Pokémon Red fixture (save_editor/tests.rs `red`),
/// with Generation I's main checksum written here.
fn red() -> Vec<u8> {
    let mut save = vec![0u8; 0x8000];
    let put = |s: &mut Vec<u8>, at: usize, b: &[u8]| s[at..at + b.len()].copy_from_slice(b);
    put(&mut save, 0x2598, &[0x80, 0x92, 0x87, 0x50]);
    put(&mut save, 0x25F6, &[0x81, 0x50]);
    save[0x25CA] = 0xFF;
    put(&mut save, 0x25F3, &[0x00, 0x30, 0x00]);
    put(&mut save, 0x2F2C, &[1, 0x99, 0xFF]);
    let mon = 0x2F34;
    save[mon] = 0x99;
    put(&mut save, mon + 1, &[0, 15]);
    save[mon + 0x21] = 5;
    put(&mut save, mon + 0x22, &[0, 20]);
    put(&mut save, 0x307E, &[0x82, 0x50]);
    save[0x30C1] = 0xFF;
    let sum = save[0x2598..0x3523]
        .iter()
        .fold(0u8, |a, b| a.wrapping_add(*b));
    save[0x3523] = !sum;
    save
}

#[test]
fn blank_saves_name_no_game() {
    for blank in [vec![], vec![0u8; 0x8000], vec![0xFF; 0x8000]] {
        assert!(is_blank(&blank));
        assert_eq!(content_evidence(blank), SaveContentEvidence::Blank);
    }
    assert!(!is_blank(&[0, 1]));
}

#[test]
fn a_recognised_save_is_a_candidate_with_its_integrity_kept_apart() {
    let evidence = content_evidence(red());
    let SaveContentEvidence::Recognised {
        game, integrity, ..
    } = evidence
    else {
        panic!("{evidence:?}");
    };
    assert!(game.contains("Pok"), "{game}");
    assert_eq!(integrity, Integrity::ChecksumsMatch);
    // The same game with a stored checksum that no longer matches is still
    // that game's structure, but never reported as intact.
    let mut changed = red();
    changed[0x3523] ^= 0x01;
    match content_evidence(changed) {
        SaveContentEvidence::Recognised { integrity, .. } => {
            assert_eq!(integrity, Integrity::ChecksumsDiffer)
        }
        SaveContentEvidence::Damaged { game } => assert!(game.contains("Pok")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn unknown_or_unreadable_saves_say_nothing() {
    let mut noise = vec![0u8; 0x2000];
    for (i, b) in noise.iter_mut().enumerate() {
        *b = (i * 7 % 251) as u8;
    }
    assert_eq!(content_evidence(noise), SaveContentEvidence::Unknown);
    let t = tempfile::tempdir().unwrap();
    let real = t.path().join("Pokemon Red.srm");
    std::fs::write(&real, red()).unwrap();
    assert!(matches!(
        file_content_evidence(&real),
        SaveContentEvidence::Recognised { .. }
    ));
    // A link is not followed, and a missing file is unknown.
    let link = t.path().join("link.srm");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(file_content_evidence(&link), SaveContentEvidence::Unknown);
    assert_eq!(
        file_content_evidence(&t.path().join("missing.srm")),
        SaveContentEvidence::Unknown
    );
}

/// Measurement only (owner 2026-12-03): how many of a folder of save copies
/// each method identifies. Run with CHRONOS_MEASURE_DIR set to a scratch
/// copy; prints counts and per-file classes, writes nothing.
#[test]
#[ignore]
fn measure_save_content_evidence_on_a_folder() {
    let Ok(dir) = std::env::var("CHRONOS_MEASURE_DIR") else {
        return;
    };
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    let mut stack = vec![std::path::PathBuf::from(dir)];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let class = match file_content_evidence(&p) {
                SaveContentEvidence::Blank => "blank".to_string(),
                SaveContentEvidence::Recognised {
                    game, integrity, ..
                } => {
                    format!("recognised: {game} ({integrity:?})")
                }
                SaveContentEvidence::Damaged { game } => format!("damaged: {game}"),
                SaveContentEvidence::Ambiguous(g) => format!("ambiguous: {g:?}"),
                SaveContentEvidence::Unknown => "unknown".to_string(),
            };
            println!("MEASURE {class} <- {}", p.display());
            *counts
                .entry(class.split(':').next().unwrap().to_string())
                .or_default() += 1;
        }
    }
    println!("MEASURE TOTALS {counts:?}");
}
