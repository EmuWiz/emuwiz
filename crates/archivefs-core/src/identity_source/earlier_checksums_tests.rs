use std::path::PathBuf;

use super::*;
use crate::identity_source::model::ExternalHash;
use crate::identity_source::stage1b_tests::{cache_with, record_for};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn import(files: &[(&str, &str)]) -> IdentityCache {
    let records = files
        .iter()
        .map(|(path, sha1)| {
            let mut record = record_for("https://romm.example", path, Some(PathBuf::from(path)));
            record.hashes = vec![ExternalHash {
                algorithm: HashAlgorithm::Sha1,
                value: (*sha1).to_string(),
            }];
            record
        })
        .collect();
    cache_with(records, "https://romm.example")
}

fn place() -> (tempfile::TempDir, EarlierChecksums) {
    let dir = tempfile::tempdir().unwrap();
    let kept = EarlierChecksums::of(&IdentityCacheLocation::new(
        dir.path(),
        IdentityProvider::Romm,
    ));
    (dir, kept)
}

#[test]
fn only_what_the_next_import_no_longer_says_is_kept_and_nothing_is_overwritten() {
    let (_dir, kept) = place();
    let first = import(&[("/g/stays", A), ("/g/moved", A), ("/g/replaced", A)]);
    let next = import(&[("/g/stays", A), ("/g/replaced", B)]);
    assert_eq!(kept.keep_before_replacing(&first, &next).unwrap(), 2);
    assert_eq!(
        kept.keep_before_replacing(&next, &import(&[])).unwrap(),
        2,
        "a second file beside the first"
    );
    let all = kept.load();
    assert_eq!(all.sha1(Path::new("/g/moved"), 1024), Some(A));
    assert_eq!(all.sha1(Path::new("/g/moved"), 1), None, "another size");
    assert_eq!(
        all.sha1(Path::new("/g/replaced"), 1024),
        None,
        "two contents were read there"
    );
}

#[test]
fn an_import_that_lists_the_same_keeps_nothing() {
    let (dir, kept) = place();
    let same = import(&[("/g/stays", A)]);
    assert_eq!(kept.keep_before_replacing(&same, &same).unwrap(), 0);
    assert!(!dir.path().join("romm").join(DIRECTORY).exists());
}

#[test]
fn a_damaged_file_proves_nothing_and_the_others_are_read() {
    let (dir, kept) = place();
    kept.keep_before_replacing(&import(&[("/g/a", A)]), &import(&[]))
        .unwrap();
    std::fs::write(dir.path().join("romm").join(DIRECTORY).join("x.json"), "{").unwrap();
    assert_eq!(kept.load().sha1(Path::new("/g/a"), 1024), Some(A));
}
