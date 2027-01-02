//! Which name a game takes when catalogues give its file different ones.
//!
//! The one rule for Rename Games and the DAT Catalogue Centre:
//! * the owner's decision for the game always wins;
//! * source priority (lower wins) only chooses between names that stand on
//!   the same checksum evidence and describe the same release;
//! * different regions, revisions, editions, translations and hacks are never
//!   settled by priority;
//! * whether a game is verified is not decided here and never changes.
//!
//! Pure: nothing is read from a game or a catalogue.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use super::library_identity_summary::region_revision_from_name;

/// One name one catalogue gives the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameCandidate {
    pub source_id: String,
    /// The catalogue's name as shown to a person.
    pub catalogue: String,
    /// The catalogue's entry name.
    pub entry_name: String,
    pub size: Option<u64>,
    pub sha1: Option<String>,
    pub md5: Option<String>,
    pub crc: Option<String>,
    /// The file inside the archive that this catalogue matched; none for a
    /// loose file, or for a result saved before this was recorded.
    #[serde(default)]
    pub member: Option<String>,
}

/// What a decision names: a catalogue and its entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CandidateKey {
    pub source_id: String,
    pub entry_name: String,
}

impl NameCandidate {
    pub fn key(&self) -> CandidateKey {
        CandidateKey {
            source_id: self.source_id.clone(),
            entry_name: self.entry_name.clone(),
        }
    }

    /// The region and revision the entry name states, in the words both pages
    /// print.
    pub fn region_and_revision(&self) -> (Option<String>, Option<String>) {
        region_and_revision_of(&self.entry_name)
    }
}

fn region_and_revision_of(name: &str) -> (Option<String>, Option<String>) {
    let (region, revision) = region_revision_from_name(name);
    (region.or_else(|| tosec_region(name)), revision)
}

/// TOSEC writes regions as country codes.
fn tosec_region(name: &str) -> Option<String> {
    groups(name, '(', ')').find_map(|group| {
        let words: Vec<&str> = group
            .split('-')
            .map(|code| match code {
                "US" => Some("USA"),
                "EU" => Some("Europe"),
                "JP" => Some("Japan"),
                "GB" => Some("UK"),
                "DE" => Some("Germany"),
                "FR" => Some("France"),
                "ES" => Some("Spain"),
                "IT" => Some("Italy"),
                _ => None,
            })
            .collect::<Option<_>>()?;
        Some(words.join(", "))
    })
}

fn groups(name: &str, open: char, close: char) -> impl Iterator<Item = &str> {
    name.split(open)
        .skip(1)
        .filter_map(move |part| part.split_once(close).map(|(inner, _)| inner.trim()))
}

/// The tags that make a release another thing: edition, translation, hack,
/// prototype and the like, and every TOSEC dump flag except "good" (`[!]`).
fn variant_tags(name: &str) -> BTreeSet<String> {
    const WORDS: &[&str] = &[
        "alpha",
        "beta",
        "proto",
        "prototype",
        "demo",
        "sample",
        "unl",
        "pirate",
        "hack",
        "edition",
        "translation",
        "translated",
        "aftermarket",
        "homebrew",
        "virtual console",
        "disc",
        "disk",
        "side",
    ];
    let mut tags: BTreeSet<String> = groups(name, '[', ']')
        .filter(|flag| *flag != "!")
        .map(str::to_ascii_lowercase)
        .collect();
    tags.extend(
        groups(name, '(', ')')
            .map(str::to_ascii_lowercase)
            .filter(|group| WORDS.iter().any(|word| group.contains(word))),
    );
    tags
}

fn differs(left: &Option<String>, right: &Option<String>) -> bool {
    matches!((left, right), (Some(l), Some(r)) if !l.eq_ignore_ascii_case(r))
}

/// Whether the two stand on the same bytes. The same file inside the archive
/// is the same bytes, even where one catalogue sums them without a header and
/// another with it. Otherwise the strongest hash both carry decides; with none
/// in common nothing is shown.
fn same_evidence(a: &NameCandidate, b: &NameCandidate) -> bool {
    match (&a.member, &b.member) {
        (Some(left), Some(right)) if left != right => return false,
        (Some(_), Some(_)) => return true,
        _ => {}
    }
    if differs_size(a, b) {
        return false;
    }
    for (l, r) in [(&a.sha1, &b.sha1), (&a.md5, &b.md5), (&a.crc, &b.crc)] {
        if let (Some(l), Some(r)) = (l, r) {
            return l.eq_ignore_ascii_case(r);
        }
    }
    false
}

fn differs_size(a: &NameCandidate, b: &NameCandidate) -> bool {
    matches!((a.size, b.size), (Some(l), Some(r)) if l != r)
}

/// Whether nothing the two names say makes them different releases.
pub(super) fn same_release(a: &str, b: &str) -> bool {
    let (a_region, a_revision) = region_and_revision_of(a);
    let (b_region, b_revision) = region_and_revision_of(b);
    !differs(&a_region, &b_region)
        // A revision one name states and the other does not is another release.
        && a_revision == b_revision
        && variant_tags(a) == variant_tags(b)
}

/// What the owner said about one game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OwnerChoice {
    Use(CandidateKey),
    /// Keep the name the file has now.
    KeepCurrent,
    /// Decide later: not asked again while nothing changes, and still open to
    /// the owner.
    Deferred,
}

/// A stored decision, with what it was made against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerDecision {
    pub choice: OwnerChoice,
    /// The caller's identity of the file when the decision was made.
    pub file: String,
    pub offered: BTreeSet<CandidateKey>,
}

impl OwnerDecision {
    pub fn new(choice: OwnerChoice, file: &str, candidates: &[NameCandidate]) -> Self {
        Self {
            choice,
            file: file.to_owned(),
            offered: candidates.iter().map(NameCandidate::key).collect(),
        }
    }

    /// A changed file, or a candidate the owner never saw, asks again.
    pub fn still_applies(&self, file: &str, candidates: &[NameCandidate]) -> bool {
        self.file == file
            && candidates
                .iter()
                .all(|candidate| self.offered.contains(&candidate.key()))
            && match &self.choice {
                OwnerChoice::Use(key) => candidates.iter().any(|c| c.key() == *key),
                OwnerChoice::KeepCurrent | OwnerChoice::Deferred => true,
            }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Every catalogue that lists it uses this name.
    OnlyName,
    Owner,
    Priority,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preference {
    Preferred {
        key: CandidateKey,
        why: Why,
    },
    /// The owner keeps the file's own name.
    KeepCurrent,
    /// The owner put it off: nothing is renamed and no page asks.
    Deferred {
        keys: Vec<CandidateKey>,
    },
    NeedsChoice {
        keys: Vec<CandidateKey>,
    },
    NoCandidates,
}

/// `priority` by source id; a source without one comes last.
pub fn choose(
    candidates: &[NameCandidate],
    priority: &BTreeMap<String, u32>,
    decision: Option<&OwnerDecision>,
    file: &str,
) -> Preference {
    let Some(first) = candidates.first() else {
        return Preference::NoCandidates;
    };
    if let Some(decision) = decision.filter(|d| d.still_applies(file, candidates)) {
        return match &decision.choice {
            OwnerChoice::Use(key) => Preference::Preferred {
                key: key.clone(),
                why: Why::Owner,
            },
            OwnerChoice::KeepCurrent => Preference::KeepCurrent,
            OwnerChoice::Deferred => Preference::Deferred {
                keys: candidates.iter().map(NameCandidate::key).collect(),
            },
        };
    }
    if candidates.iter().all(|c| c.entry_name == first.entry_name)
        && candidates.iter().all(|c| !differs_size(c, first))
    {
        return Preference::Preferred {
            key: first.key(),
            why: Why::OnlyName,
        };
    }
    let needs_choice = || Preference::NeedsChoice {
        keys: candidates.iter().map(NameCandidate::key).collect(),
    };
    let comparable = candidates.iter().enumerate().all(|(i, a)| {
        candidates[i + 1..]
            .iter()
            .all(|b| same_evidence(a, b) && same_release(&a.entry_name, &b.entry_name))
    });
    if !comparable {
        return needs_choice();
    }
    let rank = |c: &NameCandidate| priority.get(&c.source_id).copied().unwrap_or(u32::MAX);
    let best = candidates.iter().map(rank).min().unwrap_or(u32::MAX);
    let mut top = candidates.iter().filter(|c| rank(c) == best);
    match top.next() {
        Some(winner) if top.all(|c| c.entry_name == winner.entry_name) => Preference::Preferred {
            key: winner.key(),
            why: Why::Priority,
        },
        _ => needs_choice(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(source: &str, entry: &str) -> NameCandidate {
        NameCandidate {
            source_id: source.into(),
            catalogue: source.into(),
            entry_name: entry.into(),
            size: Some(32),
            sha1: Some("aa".into()),
            md5: None,
            crc: Some("01".into()),
            member: None,
        }
    }

    fn first_wins() -> BTreeMap<String, u32> {
        BTreeMap::from([("a".to_owned(), 10), ("b".to_owned(), 20)])
    }

    fn pick(candidates: &[NameCandidate]) -> Preference {
        choose(candidates, &first_wins(), None, "f")
    }

    fn chosen(source: &str, entry: &str, why: Why) -> Preference {
        Preference::Preferred {
            key: CandidateKey {
                source_id: source.into(),
                entry_name: entry.into(),
            },
            why,
        }
    }

    #[test]
    fn priority_settles_two_conventions_for_the_same_release() {
        let two = [
            named("b", "Bionic Commando (1992)(Capcom)(EU)"),
            named("a", "Bionic Commando (Europe)"),
        ];
        assert_eq!(
            pick(&two),
            chosen("a", "Bionic Commando (Europe)", Why::Priority)
        );
        assert!(matches!(
            choose(&two, &BTreeMap::new(), None, "f"),
            Preference::NeedsChoice { .. }
        ));
    }

    #[test]
    fn priority_never_settles_other_checksums() {
        let mut other = named("b", "Game (Europe)");
        other.sha1 = Some("bb".into());
        let two = [named("a", "Game One (Europe)"), other.clone()];
        assert!(matches!(pick(&two), Preference::NeedsChoice { .. }));
        other.sha1 = None;
        other.crc = None;
        assert!(matches!(
            pick(&[named("a", "Game One (Europe)"), other]),
            Preference::NeedsChoice { .. }
        ));
    }

    #[test]
    fn one_member_summed_with_and_without_its_header_is_one_dump() {
        let mut headerless = named("a", "Rampage (USA)");
        let mut headered = named("b", "Rampage (1989)(Activision)(NTSC)");
        headered.size = Some(160);
        headered.sha1 = Some("bb".into());
        headered.crc = Some("02".into());
        let two = [headered.clone(), headerless.clone()];
        assert!(matches!(pick(&two), Preference::NeedsChoice { .. }));
        headerless.member = Some("Rampage (USA).a78".into());
        headered.member = Some("Rampage (USA).a78".into());
        assert_eq!(
            pick(&[headered.clone(), headerless.clone()]),
            chosen("a", "Rampage (USA)", Why::Priority)
        );
        headered.member = Some("Rampage [b1].a78".into());
        headered.sha1.clone_from(&headerless.sha1);
        headered.size = headerless.size;
        assert!(matches!(
            pick(&[headered, headerless]),
            Preference::NeedsChoice { .. }
        ));
    }

    #[test]
    fn distinct_releases_are_never_merged() {
        for (left, right) in [
            ("Game (Europe)", "Game (USA)"),
            ("Game (Europe)", "Game (1990)(Co)(US)"),
            ("Game (Europe)", "Game (Europe) (Rev 1)"),
            ("Game (Europe)", "Game (Europe) (Beta)"),
            ("Game (Europe)", "Game (Europe) (Virtual Console)"),
            ("Game (Europe)", "Game (Europe) [tr es]"),
            ("Game (Europe)", "Game (Europe) [h Hacker]"),
            ("Game (Europe)", "Game (Europe) (Limited Edition)"),
        ] {
            let two = [named("a", left), named("b", right)];
            assert!(
                matches!(pick(&two), Preference::NeedsChoice { .. }),
                "{left} / {right}"
            );
        }
    }

    #[test]
    fn the_owner_wins_until_the_game_or_the_candidates_change() {
        let mut two = vec![named("a", "Game (Europe)"), named("b", "Game (USA)")];
        let usa = two[1].key();
        let said = OwnerDecision::new(OwnerChoice::Use(usa), "f", &two);
        assert_eq!(
            choose(&two, &first_wins(), Some(&said), "f"),
            chosen("b", "Game (USA)", Why::Owner)
        );
        let keep = OwnerDecision::new(OwnerChoice::KeepCurrent, "f", &two);
        assert_eq!(
            choose(&two, &first_wins(), Some(&keep), "f"),
            Preference::KeepCurrent
        );
        assert!(matches!(
            choose(&two, &first_wins(), Some(&said), "changed"),
            Preference::NeedsChoice { .. }
        ));
        let later = OwnerDecision::new(OwnerChoice::Deferred, "f", &two);
        assert!(matches!(
            choose(&two, &first_wins(), Some(&later), "f"),
            Preference::Deferred { .. }
        ));
        assert!(matches!(
            choose(&two, &first_wins(), Some(&later), "changed"),
            Preference::NeedsChoice { .. }
        ));
        two.push(named("c", "Game (Japan)"));
        assert!(matches!(
            choose(&two, &first_wins(), Some(&said), "f"),
            Preference::NeedsChoice { .. }
        ));
    }
}
