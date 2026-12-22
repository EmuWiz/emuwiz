use super::*;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);
const SNES: &str = "Nintendo - Super Nintendo Entertainment System";
const CHT: &str = "cheats = 2\ncheat0_desc = \"Infinite Lives\"\ncheat0_code = \"7E0DBE63\"\ncheat0_enable = false\ncheat1_desc = \"Level select\"\ncheat1_code = \"7E0DBF01\"\ncheat1_enable = false\n";

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "emuwiz-leads-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn write(&self, relative: &str) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, CHT).unwrap();
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn archive(name: &str, platform: &str) -> CheatCandidateArchive {
    CheatCandidateArchive {
        display_name: name.to_string(),
        platform: Some(platform.to_string()),
        region: None,
        serial: None,
        content_hash: None,
        content_basename: Some(name.to_string()),
    }
}

fn catalogue(root: &Root) -> PathBuf {
    root.write(&format!("catalogue/{SNES}/Super Mario World (USA).cht"));
    root.write("catalogue/Sega - Mega Drive - Genesis/Sonic (USA).cht");
    root.0.join("catalogue")
}

#[test]
fn a_name_and_system_match_is_an_untested_lead_that_may_differ_per_version() {
    let root = Root::new();
    let catalogue = catalogue(&root);
    let lead = look_in(&catalogue, &archive("Super Mario World (USA)", SNES));
    assert_eq!(
        lead,
        Lead::Found {
            sets: 1,
            exact: false,
            at_least: false
        }
    );
    let line = lead_line(&lead);
    assert_eq!(
        line,
        "1 cheat file in the public list may fit this game. EmuWiz hasn't tested them."
    );
    assert!(!line.contains("codes"), "no total of codes: {line}");
    assert!(!line.to_lowercase().contains("verified"));
    assert_eq!(lead_button(&lead), "See the codes");
    assert!(lead_details(&lead).contains("may differ per version"));
}

#[test]
fn a_game_the_installed_list_does_not_have_says_so() {
    let root = Root::new();
    let catalogue = catalogue(&root);
    assert_eq!(
        look_in(&catalogue, &archive("Chrono Trigger (USA)", SNES)),
        Lead::NoMatch
    );
    // The same title on another system's folder is not this game's list.
    assert_eq!(
        look_in(&catalogue, &archive("Sonic (USA)", SNES)),
        Lead::NoMatch
    );
    assert!(lead_line(&Lead::NoMatch).contains("no codes for this game"));
    assert_eq!(lead_button(&Lead::NoMatch), "Open Cheats & Mods");
}

#[test]
fn without_an_installed_list_it_never_claims_the_game_has_codes() {
    let root = Root::new();
    let lead = look(&root.0, &archive("Super Mario World (USA)", SNES));
    assert_eq!(lead, Lead::NoList);
    let line = lead_line(&lead);
    assert!(line.contains("has not downloaded the public cheat list"));
    assert!(line.contains("cannot say whether it has codes for this game"));
    assert!(!line.contains("may fit this game"));
    assert_eq!(lead_button(&lead), "Download the list");
}

#[test]
fn open_in_cheats_is_handed_over_once() {
    let mut leads = UntestedLeads {
        open_cheats: Some((7, true)),
        ..Default::default()
    };
    assert_eq!(leads.take_open_cheats(), Some((7, true)));
    assert_eq!(leads.take_open_cheats(), None);
}

#[test]
fn an_unreadable_list_is_not_called_a_missing_one() {
    let line = lead_line(&Lead::Unreadable);
    assert!(line.contains("could not be read"));
    assert!(!line.contains("has not downloaded"));
    assert!(!line.contains("may fit this game"));
}

#[test]
fn a_list_that_hit_its_limit_says_at_least() {
    let line = lead_line(&Lead::Found {
        sets: 5,
        exact: false,
        at_least: true,
    });
    assert!(line.starts_with("At least 5 cheat files"), "{line}");
}

#[test]
fn the_list_is_read_once_while_it_is_the_same() {
    let root = Root::new();
    let catalogue = catalogue(&root);
    let first = snapshot_of(&catalogue);
    let again = snapshot_of(&catalogue);
    assert!(
        Arc::ptr_eq(&first, &again),
        "the same list is not read again"
    );
}
