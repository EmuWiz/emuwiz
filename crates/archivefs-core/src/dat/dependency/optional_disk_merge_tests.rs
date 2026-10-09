//! Owning-set optionality must not terminate a required borrow's merge chain.

use super::*;
use crate::dat::set::{MemberClass, classify_disk_member};

fn chain(intermediaries: usize) -> Vec<DatGameEntry> {
    let mut root = game("root", vec![]);
    root.disks = vec![disk("root-image", 'a')];
    let mut games = vec![root];
    for index in 1..=intermediaries {
        let provider = &games[index - 1];
        let mut middle = game(&format!("middle{index}"), vec![]);
        middle.rom_of = Some(provider.name.clone());
        let mut alias = merged_disk("alias", 'a', provider.disks[0].name.as_deref().unwrap());
        alias.optional = Some("yes".into());
        middle.disks = vec![alias];
        games.push(middle);
    }
    let mut child = game("child", vec![]);
    child.rom_of = Some(games.last().unwrap().name.clone());
    child.disks = vec![merged_disk("child-image", 'a', "alias")];
    games.push(child);
    games
}

fn evidence_at(games: &[DatGameEntry], owner: usize) -> CollectionEvidence {
    CollectionEvidence::build(
        &[],
        &[chd("image.chd", 'a', None, vec![disk_ref(owner, games, 0)])],
        games,
        true,
    )
}

#[test]
fn required_borrow_follows_one_or_many_optional_merged_intermediaries() {
    for intermediaries in [1, 2, 4] {
        let games = chain(intermediaries);
        let resolved = resolve(&games, &evidence_at(&games, 0));
        assert_eq!(resolved["child"].0, SetState::Complete);
        assert_eq!(
            only_outcome(&resolved, "child", DependencyKind::MergedDisk),
            DependencyOutcome::Satisfied
        );
        for middle in &games[1..=intermediaries] {
            assert_eq!(
                classify_disk_member(&middle.disks[0]),
                MemberClass::OptionalPhysical
            );
            assert_eq!(resolved[&middle.name].0, SetState::Complete);
            assert!(requirements(&resolved, &middle.name, DependencyKind::MergedDisk).is_empty());
        }
    }
}

#[test]
fn optional_owner_does_not_require_content_that_its_required_borrower_needs() {
    let games = chain(2);
    let resolved = resolve(&games, &nothing_found(&games));
    for owner in ["middle1", "middle2"] {
        assert_eq!(resolved[owner].0, SetState::Complete);
        assert_eq!(state_of(&resolved, owner), DependencyState::Satisfied);
    }
    assert_eq!(resolved["child"].0, SetState::Incomplete);
    assert_eq!(state_of(&resolved, "child"), DependencyState::Missing);
}

#[test]
fn local_optional_evidence_cannot_satisfy_an_undeclared_merged_member() {
    let mut games = chain(1);
    games[1].disks[0].merge = Some("undeclared-image".into());
    // Even exact positional evidence for the optional alias cannot bypass
    // the catalogue relationship that the required consumer must resolve.
    let resolved = resolve(&games, &evidence_at(&games, 1));
    assert_eq!(
        resolved["child"].0,
        SetState::NeedsReview(NeedsReviewReason::ContradictoryDependencyMetadata)
    );
    assert_eq!(state_of(&resolved, "child"), DependencyState::Contradictory);
    assert_eq!(
        only_outcome(&resolved, "child", DependencyKind::MergedDisk),
        DependencyOutcome::Contradictory
    );
    assert_eq!(resolved["middle1"].0, SetState::Complete);
}

#[test]
fn optional_intermediary_faults_cannot_be_masked_by_local_disk_evidence() {
    for (fault, expected) in [
        ("missing-provider", DependencyOutcome::Contradictory),
        (
            "missing-provider-declaration",
            DependencyOutcome::Contradictory,
        ),
        ("duplicate-provider", DependencyOutcome::Ambiguous),
        ("duplicate-member", DependencyOutcome::Ambiguous),
        ("wrong-identity", DependencyOutcome::Contradictory),
        ("cycle", DependencyOutcome::Cycle),
    ] {
        let mut games = chain(1);
        match fault {
            "missing-provider" => games[1].rom_of = Some("undeclared".into()),
            "missing-provider-declaration" => games[1].rom_of = None,
            "duplicate-provider" => games.push(games[0].clone()),
            "duplicate-member" => {
                let duplicate = games[0].disks[0].clone();
                games[0].disks.push(duplicate);
            }
            "wrong-identity" => games[0].disks[0].sha1 = Some(hash('b')),
            "cycle" => {
                games[0].rom_of = Some("middle1".into());
                games[0].disks[0].merge = Some("alias".into());
                games[0].disks[0].optional = Some("yes".into());
            }
            _ => unreachable!(),
        }
        let resolved = resolve(&games, &evidence_at(&games, 1));
        assert_ne!(resolved["child"].0, SetState::Complete, "{fault}");
        assert_eq!(
            only_outcome(&resolved, "child", DependencyKind::MergedDisk),
            expected,
            "{fault}"
        );
    }
}

#[test]
fn required_merge_checks_an_optional_roots_delta_parent() {
    for supplied in [false, true] {
        let mut games = chain(2);
        games[0].disks[0].optional = Some("yes".into());
        let mut disks = vec![chd(
            "root.chd",
            'a',
            Some('z'),
            vec![disk_ref(0, &games, 0)],
        )];
        if supplied {
            disks.push(chd("delta-parent.chd", 'z', None, vec![]));
        }
        let resolved = resolve(
            &games,
            &CollectionEvidence::build(&[], &disks, &games, true),
        );
        assert_eq!(resolved["root"].0, SetState::Complete);
        assert_eq!(
            resolved["child"].0,
            if supplied {
                SetState::Complete
            } else {
                SetState::Incomplete
            }
        );
        assert_eq!(
            only_outcome(&resolved, "child", DependencyKind::MergedDisk),
            if supplied {
                DependencyOutcome::Satisfied
            } else {
                DependencyOutcome::Missing
            }
        );
    }
}

#[test]
fn optional_merge_uses_rom_source_before_distinct_clone_lineage() {
    let mut games = chain(1);
    games[1].clone_of = Some("lineage".into());
    let mut lineage = game("lineage", vec![]);
    lineage.disks = vec![disk("root-image", 'b')];
    games.push(lineage);
    let resolved = resolve(&games, &evidence_at(&games, 0));
    assert_eq!(resolved["child"].0, SetState::Complete);
    assert_eq!(
        only_outcome(&resolved, "child", DependencyKind::MergedDisk),
        DependencyOutcome::Satisfied
    );
}

#[test]
fn optional_merge_preserves_dump_status_refusals_for_required_borrowing() {
    for status in ["nodump", "baddump"] {
        let mut games = chain(1);
        games[1].disks[0].status = Some(status.into());
        let resolved = resolve(&games, &evidence_at(&games, 1));
        assert_ne!(resolved["child"].0, SetState::Complete);
        assert_eq!(
            only_outcome(&resolved, "child", DependencyKind::MergedDisk),
            DependencyOutcome::Unsupported
        );
    }
}
