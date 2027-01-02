//! Earlier research results: a read-only look at the run folders the research tools already wrote.
//!
//! Nothing here starts research, writes, renames or deletes. It reads the small text files of each finished model run
//! (`REPORT.md`, `recipes.json`, `SOURCE-FILE.txt`, `SHA1`) under `<collection>/systems/<system>/<game>/<sha8>/local-<time>/`
//! and the person's own confirmations under `<collection>/discoveries/verified/<system>/<sha1>.json`.
//!
//! A finding is only ever shown as one of two things: *experimental* (a model's lead, or a screen change the emulator
//! reproduced; nobody has looked at the picture) or *confirmed by you* (the person marked it with the research tools'
//! `confirm` step). The model's own wording never turns a finding into a confirmed one.
//!
//! An unreadable collection is reported as unavailable, never as "no results".
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Largest text file read from a run folder.
const MAX_FILE: u64 = 2 * 1024 * 1024;
/// Most run folders read in one look (newest first).
pub const MAX_RUNS: usize = 200;
/// Longest text kept for a title or a short description.
const MAX_TITLE: usize = 140;
const MAX_TEXT: usize = 600;

/// How far a finding can be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// A lead from a model or a reproduced screen change; nobody has confirmed it.
    Experimental,
    /// The person confirmed it (date as the research tools wrote it).
    ConfirmedByYou(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingSummary {
    /// 1-based, as the research tools number findings in `recipes.json`.
    pub number: usize,
    pub title: String,
    pub description: String,
    /// The tools' own status words (`unverified lead`, `screen change reproduced ...`), shown as detail only.
    pub tool_status: String,
    /// An emulator experiment stands behind this finding.
    pub has_experiment: bool,
    pub trust: Trust,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSummary {
    pub game: String,
    pub system_id: String,
    pub sha1: String,
    /// `20261230T232710Z`, as in the folder name.
    pub when: String,
    pub model: String,
    pub folder: PathBuf,
    pub findings: Vec<FindingSummary>,
    pub pictures: usize,
    pub has_report: bool,
}

impl RunSummary {
    /// The run left a report or a finding. One that stopped before that says nothing about its game.
    pub fn left_a_result(&self) -> bool {
        self.has_report || !self.findings.is_empty()
    }
}

/// The runs that left a result, in the same order, and how many stopped before they wrote anything.
pub fn with_results(runs: &[RunSummary]) -> (Vec<&RunSummary>, usize) {
    let kept: Vec<&RunSummary> = runs.iter().filter(|r| r.left_a_result()).collect();
    let stopped = runs.len() - kept.len();
    (kept, stopped)
}

/// The one sentence pages show instead of listing the runs that stopped early. Empty when there are none.
pub fn stopped_runs_text(runs: usize) -> String {
    match runs {
        0 => String::new(),
        1 => "1 research run stopped before it wrote a report, so it says nothing about its game. It is not listed here."
            .into(),
        n => format!(
            "{n} research runs stopped before they wrote a report, so they say nothing about their games. They are not listed here."
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultsScan {
    /// The results could not be looked at (plain reason). This is not "no results".
    Unavailable(String),
    /// Newest first; may be empty when this system has genuinely never been researched.
    Runs(Vec<RunSummary>),
}

fn cap(text: &str, max: usize) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let clean = clean.trim();
    if clean.chars().count() <= max {
        clean.to_string()
    } else {
        let mut out: String = clean.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// Reads a small regular file (never through a link).
fn read_small(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_FILE)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// Lists the real sub-folders of `dir` (links are ignored), or why it cannot be read.
fn sub_folders(dir: &Path) -> Result<Vec<PathBuf>, std::io::Error> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `Model: name via something.` from the second line of a report; empty when absent.
fn model_of(report: &str) -> String {
    let Some(start) = report.find("Model: ") else {
        return String::new();
    };
    let rest = &report[start + "Model: ".len()..];
    let line = rest.lines().next().unwrap_or("");
    let line = line.split(" via ").next().unwrap_or(line);
    cap(line.trim_end_matches('.'), 80)
}

fn title_of(report: &str, fallback: &str) -> String {
    report
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .map(|t| t.trim().trim_end_matches("(local researcher)").trim())
        .filter(|t| !t.is_empty())
        .map(|t| cap(t, MAX_TITLE))
        .unwrap_or_else(|| cap(fallback, MAX_TITLE))
}

/// The person's confirmations for one file hash: (title, date).
fn confirmations(collection: &Path, system_id: &str, sha1: &str) -> Vec<(String, String)> {
    let path = collection
        .join("discoveries")
        .join("verified")
        .join(system_id)
        .join(format!("{sha1}.json"));
    let Some(text) = read_small(&path) else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|i| {
            Some((
                i.get("title")?.as_str()?.to_string(),
                i.get("confirmed_by_owner")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ))
        })
        .collect()
}

fn read_run(collection: &Path, system_id: &str, folder: &Path) -> Option<RunSummary> {
    let when = file_name(folder).strip_prefix("local-")?.to_string();
    let sha1 = read_small(&folder.join("SHA1"))
        .map(|s| s.trim().to_lowercase())
        .filter(|s| s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()))?;
    let report = read_small(&folder.join("REPORT.md"));
    let game_slug = folder
        .parent()
        .and_then(Path::parent)
        .map(file_name)
        .unwrap_or_default();
    let game = title_of(report.as_deref().unwrap_or(""), &game_slug);
    let confirmed = confirmations(collection, system_id, &sha1);
    let mut findings = Vec::new();
    if let Some(Value::Array(items)) = read_small(&folder.join("recipes.json"))
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    {
        for (i, item) in items.iter().enumerate() {
            let text = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("");
            let title = cap(text("title"), MAX_TITLE);
            let trust = confirmed
                .iter()
                .find(|(t, _)| *t == text("title"))
                .map(|(_, date)| Trust::ConfirmedByYou(date.clone()))
                .unwrap_or(Trust::Experimental);
            findings.push(FindingSummary {
                number: i + 1,
                title,
                description: cap(text("description"), MAX_TEXT),
                tool_status: cap(text("status"), 80),
                has_experiment: !item.get("recipe").map(Value::is_null).unwrap_or(true),
                trust,
            });
        }
    }
    let pictures = fs::read_dir(folder.join("shots"))
        .map(|d| {
            d.filter_map(Result::ok)
                .filter(|e| {
                    e.file_type().map(|t| t.is_file()).unwrap_or(false)
                        && e.path().extension().is_some_and(|x| x == "png")
                })
                .count()
        })
        .unwrap_or(0);
    Some(RunSummary {
        game,
        system_id: system_id.to_string(),
        sha1,
        when,
        model: report.as_deref().map(model_of).unwrap_or_default(),
        folder: folder.to_path_buf(),
        findings,
        pictures,
        has_report: report.is_some(),
    })
}

/// Reads the earlier model runs of one system, newest first. Blocking file reads: call from a worker thread.
pub fn scan(collection: &Path, system_id: &str) -> ResultsScan {
    let valid_id = !system_id.is_empty()
        && system_id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !valid_id {
        return ResultsScan::Unavailable(
            "that system name is not one the research tools use".into(),
        );
    }
    match fs::metadata(collection) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return ResultsScan::Unavailable("the research folder is not a folder".into()),
        Err(e) => {
            return ResultsScan::Unavailable(format!(
                "the research folder cannot be opened ({})",
                e.kind()
            ));
        }
    }
    let systems = collection.join("systems");
    match fs::symlink_metadata(&systems) {
        // No results folder at all: nothing has ever been researched here. That is a real "none".
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ResultsScan::Runs(Vec::new()),
        Err(e) => {
            return ResultsScan::Unavailable(format!(
                "the research results cannot be looked at ({})",
                e.kind()
            ));
        }
        Ok(m) if !m.is_dir() => {
            return ResultsScan::Unavailable("the research results folder is not a folder".into());
        }
        Ok(_) => {}
    }
    let system_dir = systems.join(system_id);
    let games = match sub_folders(&system_dir) {
        Ok(g) => g,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ResultsScan::Runs(Vec::new());
        }
        Err(e) => {
            return ResultsScan::Unavailable(format!(
                "the results for this system cannot be read ({})",
                e.kind()
            ));
        }
    };
    let mut runs: Vec<RunSummary> = Vec::new();
    let mut unreadable = 0usize;
    for game in games {
        let revisions = match sub_folders(&game) {
            Ok(r) => r,
            Err(_) => {
                unreadable += 1;
                continue;
            }
        };
        for revision in revisions {
            match sub_folders(&revision) {
                Ok(folders) => {
                    for folder in folders {
                        if let Some(run) = read_run(collection, system_id, &folder) {
                            runs.push(run);
                        }
                    }
                }
                Err(_) => unreadable += 1,
            }
        }
    }
    if runs.is_empty() && unreadable > 0 {
        return ResultsScan::Unavailable(format!(
            "{unreadable} results folder(s) could not be read, so nothing can be shown"
        ));
    }
    runs.sort_by(|a, b| b.when.cmp(&a.when).then_with(|| a.game.cmp(&b.game)));
    // The limit counts real results only: runs that stopped early never push one out, and their number stays true.
    let mut kept = 0;
    runs.retain(|r| {
        kept += usize::from(r.left_a_result());
        kept <= MAX_RUNS || !r.left_a_result()
    });
    ResultsScan::Runs(runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    const SHA: &str = "1da4b3fc92a6572e70d748ebad346aeb291f89f3";

    fn run_folder(root: &Path, when: &str) -> PathBuf {
        root.join("systems/megadrive/made-up-game/1da4b3fc")
            .join(format!("local-{when}"))
    }

    fn make_run(root: &Path, when: &str, titles: &[&str]) -> PathBuf {
        let f = run_folder(root, when);
        write(&f.join("SHA1"), SHA);
        write(
            &f.join("REPORT.md"),
            "\n# Made-up Game (USA) (local researcher)\nMega Drive, SHA-1 x. Model: made-up-model via my ai.\n",
        );
        let items: Vec<Value> = titles
            .iter()
            .map(|t| {
                serde_json::json!({"title": t, "description": "a made-up lead", "status": "unverified lead", "recipe": null})
            })
            .collect();
        write(&f.join("recipes.json"), &Value::Array(items).to_string());
        write(&f.join("shots/exp01.png"), "x");
        write(&f.join("shots/exp02.png"), "x");
        f
    }

    #[test]
    fn a_missing_collection_is_unavailable_not_empty() {
        let dir = tempfile::tempdir().unwrap();
        let scan = scan(&dir.path().join("nope"), "megadrive");
        assert!(matches!(scan, ResultsScan::Unavailable(_)), "{scan:?}");
    }

    #[test]
    fn a_collection_that_never_researched_this_system_has_no_results() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(scan(dir.path(), "megadrive"), ResultsScan::Runs(Vec::new()));
        fs::create_dir_all(dir.path().join("systems/snes")).unwrap();
        assert_eq!(scan(dir.path(), "megadrive"), ResultsScan::Runs(Vec::new()));
    }

    #[test]
    fn an_unreadable_results_folder_is_unavailable_not_empty() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        make_run(dir.path(), "20261230T232710Z", &["A lead"]);
        let games = dir.path().join("systems/megadrive");
        fs::set_permissions(&games, fs::Permissions::from_mode(0o000)).unwrap();
        let got = scan(dir.path(), "megadrive");
        fs::set_permissions(&games, fs::Permissions::from_mode(0o755)).unwrap();
        // Root can read anything; only a normal user is refused.
        if std::fs::read_dir(&games).is_ok() {
            return;
        }
        assert!(matches!(got, ResultsScan::Unavailable(_)), "{got:?}");
    }

    #[test]
    fn a_run_is_listed_with_its_game_model_findings_and_pictures() {
        let dir = tempfile::tempdir().unwrap();
        make_run(
            dir.path(),
            "20261230T232710Z",
            &["First lead", "Second lead"],
        );
        let ResultsScan::Runs(runs) = scan(dir.path(), "megadrive") else {
            panic!("unavailable");
        };
        assert_eq!(runs.len(), 1);
        let r = &runs[0];
        assert_eq!(r.game, "Made-up Game (USA)");
        assert_eq!(r.model, "made-up-model");
        assert_eq!(r.when, "20261230T232710Z");
        assert_eq!(r.pictures, 2);
        assert!(r.has_report);
        assert_eq!(r.findings.len(), 2);
        assert_eq!(r.findings[1].number, 2);
        assert!(r.findings.iter().all(|f| f.trust == Trust::Experimental));
    }

    #[test]
    fn only_the_persons_own_confirmation_makes_a_finding_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        make_run(
            dir.path(),
            "20261230T232710Z",
            &["First lead", "Second lead"],
        );
        // The model's own words never confirm anything, even a title that says so.
        let f = run_folder(dir.path(), "20261230T232710Z");
        write(
            &f.join("recipes.json"),
            r#"[{"title":"First lead","description":"verified and confirmed real","status":"confirmed","recipe":null},
                {"title":"Second lead","description":"d","status":"unverified lead","recipe":null}]"#,
        );
        let ResultsScan::Runs(before) = scan(dir.path(), "megadrive") else {
            panic!()
        };
        assert!(
            before[0]
                .findings
                .iter()
                .all(|f| f.trust == Trust::Experimental)
        );
        write(
            &dir.path()
                .join(format!("discoveries/verified/megadrive/{SHA}.json")),
            r#"[{"title":"Second lead","confirmed_by_owner":"2026-12-30"}]"#,
        );
        let ResultsScan::Runs(after) = scan(dir.path(), "megadrive") else {
            panic!()
        };
        assert_eq!(after[0].findings[0].trust, Trust::Experimental);
        assert_eq!(
            after[0].findings[1].trust,
            Trust::ConfirmedByYou("2026-12-30".into())
        );
    }

    #[test]
    fn newest_first_and_links_and_odd_folders_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        make_run(dir.path(), "20261201T000000Z", &["Old"]);
        make_run(dir.path(), "20261230T000000Z", &["New"]);
        // A documented-codes folder and a link are not model runs.
        let game = dir.path().join("systems/megadrive/made-up-game/1da4b3fc");
        fs::create_dir_all(game.join("published-1")).unwrap();
        std::os::unix::fs::symlink("/", game.join("local-20270101T000000Z")).unwrap();
        let ResultsScan::Runs(runs) = scan(dir.path(), "megadrive") else {
            panic!()
        };
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].when, "20261230T000000Z");
    }

    #[test]
    fn hostile_text_is_cut_and_a_bad_system_name_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let f = make_run(dir.path(), "20261230T232710Z", &["x"]);
        let long = "y".repeat(5000);
        write(
            &f.join("recipes.json"),
            &format!(
                r#"[{{"title":"{long}","description":"{long}\u0007","status":"s","recipe":null}}]"#
            ),
        );
        let ResultsScan::Runs(runs) = scan(dir.path(), "megadrive") else {
            panic!()
        };
        assert!(runs[0].findings[0].title.chars().count() <= MAX_TITLE + 1);
        assert!(runs[0].findings[0].description.chars().count() <= MAX_TEXT + 1);
        assert!(matches!(
            scan(dir.path(), "../etc"),
            ResultsScan::Unavailable(_)
        ));
    }

    #[test]
    fn runs_that_stopped_early_are_counted_and_never_hide_an_older_result() {
        let dir = tempfile::tempdir().unwrap();
        make_run(dir.path(), "20261201T000000Z", &["real"]);
        for i in 0..MAX_RUNS + 5 {
            let f = make_run(dir.path(), &format!("20261230T{i:06}Z"), &[]);
            fs::remove_file(f.join("REPORT.md")).unwrap();
        }
        let ResultsScan::Runs(runs) = scan(dir.path(), "megadrive") else {
            panic!()
        };
        let (kept, stopped) = with_results(&runs);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].when, "20261201T000000Z");
        assert_eq!(stopped, MAX_RUNS + 5);
        assert!(stopped_runs_text(0).is_empty());
        assert!(stopped_runs_text(1).starts_with("1 research run stopped"));
        assert!(stopped_runs_text(3).contains("They are not listed here"));
    }
}
