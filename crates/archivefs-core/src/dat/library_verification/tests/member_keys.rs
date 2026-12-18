//! `Database::stored_member_keys_for_archives`: the cheap archive-member
//! identity, from saved evidence only (no archive is opened).
use super::*;
use crate::database::{MemberKeyEvidence, MemberKeyScope};

const MATCHING: &[u8] = b"matching synthetic tape";
const MATCHING_SHA1: &str = "3841bbf35b3033e9f06b30c4d6f9d9127a8288b3";

fn keys(
    f: &Fixture,
    ids: &[i64],
) -> std::collections::HashMap<i64, crate::database::StoredMemberKey> {
    Database::open_read_only(&f.db)
        .unwrap()
        .stored_member_keys_for_archives(ids)
        .unwrap()
}

#[test]
fn a_verified_zip_member_has_a_stored_key_even_after_the_archive_is_gone() {
    let f = Fixture::new();
    f.add(1, "good.zip", Some(b"x"), Some("ZX Spectrum"));
    f.zip("good.zip", "game.tap", MATCHING);
    f.add(2, "loose.tap", Some(MATCHING), Some("ZX Spectrum"));
    f.add(3, "none.tap", Some(b"different tape"), Some("ZX Spectrum"));
    f.add(4, "unchecked.tap", Some(MATCHING), None);
    assert_eq!(f.run().verified, 2);

    // The source disappears: the identity was saved and is not lost.
    std::fs::remove_file(f.root.join("good.zip")).unwrap();
    let all = keys(&f, &[1, 2, 3, 4, 99]);

    let zip = &all[&1];
    assert_eq!(zip.scope, MemberKeyScope::ArchiveMember);
    assert_eq!(zip.evidence, MemberKeyEvidence::StoredCatalogueHash);
    assert_eq!(zip.key.archive_id, Some(1));
    assert_eq!(zip.key.member_name, "game.tap");
    assert_eq!(zip.key.sha1.as_deref(), Some(MATCHING_SHA1));
    assert_eq!(
        zip.key.as_text(),
        format!("archive:1|member:game.tap|sha1:{MATCHING_SHA1}")
    );

    let loose = &all[&2];
    assert_eq!(loose.scope, MemberKeyScope::WholeFile);
    assert_eq!(loose.key.member_name, "loose.tap");
    assert_eq!(loose.key.sha1.as_deref(), Some(MATCHING_SHA1));

    // A genuine non-match, an unchecked game and an unknown id have no key:
    // nothing is invented.
    assert!(!all.contains_key(&3) && !all.contains_key(&4) && !all.contains_key(&99));
}

#[test]
fn the_single_form_equals_the_batch_and_needs_no_archive_access() {
    let f = Fixture::new();
    f.add(1, "good.zip", Some(b"x"), Some("ZX Spectrum"));
    f.zip("good.zip", "game.tap", MATCHING);
    f.run();
    // Corrupt the archive after the check: the saved key is unaffected
    // because nothing opens it.
    std::fs::write(f.root.join("good.zip"), b"broken").unwrap();
    let db = Database::open_read_only(&f.db).unwrap();
    assert_eq!(
        db.stored_member_key_for_archive(1).unwrap(),
        keys(&f, &[1]).remove(&1)
    );
    assert_eq!(
        db.stored_member_key_for_archive(1)
            .unwrap()
            .unwrap()
            .key
            .member_name,
        "game.tap"
    );
}

#[test]
fn a_saved_match_without_a_usable_hash_is_name_only() {
    let f = Fixture::new();
    f.add(1, "good.zip", Some(b"x"), Some("ZX Spectrum"));
    f.zip("good.zip", "game.tap", MATCHING);
    f.run();
    let mut saved = Database::open_read_only(&f.db)
        .unwrap()
        .library_dat_identities_for_item(1)
        .unwrap()
        .remove(0);
    saved.matched_entries.clear();
    let key = crate::database::member_key_from_saved(1, &saved, "good.zip").unwrap();
    assert_eq!(key.evidence, MemberKeyEvidence::NameOnly);
    assert_eq!(key.key.sha1, None);
    assert_eq!(key.key.member_name, "game.tap");
}
