//! `emuwiz-cli dat names [--database <path>] [list | use <game> <n> | keep <game> | later <game> | ask-again <game>]`.
//!
//! The names a system's catalogues give one game differently, and the
//! person's decision about them, as Rename Games shows them
//! (`archivefs_core::SavedNameCandidates`). `list` reads only. The
//! others save one decision in the file of names beside the library; the
//! library itself and the games are never changed by this command.

use archivefs_core::dat::name_preference::OwnerChoice;
use archivefs_core::Database;

const USAGE: &str = "usage: dat names [--database <path>] [list | use <game> <n> | keep <game> | \
                     later <game> | ask-again <game>]\n\
                     \x20 <game> is the number `list` prints first; <n> the number of the name to use.";

pub fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let mut database = None;
    let mut words = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--database" => database = Some(args.next().ok_or(USAGE)?),
            _ => words.push(arg),
        }
    }
    let path = match database {
        Some(path) => std::path::PathBuf::from(path),
        None => archivefs_core::default_database_path()?,
    };
    let game = |word: Option<&String>| -> Result<i64, Box<dyn std::error::Error>> {
        Ok(word.ok_or(USAGE)?.parse::<i64>().map_err(|_| USAGE)?)
    };
    let words: Vec<&String> = words.iter().collect();
    match words.first().map(|word| word.as_str()) {
        None | Some("list") => {
            let db = Database::open_read_only(&path)?;
            let mut all = db.all_name_candidates()?;
            all.sort_by_key(|one| one.archive_id);
            if all.is_empty() {
                println!("No game is named differently by its catalogues.");
            }
            for one in all {
                let decision = match one.standing_decision().map(|decision| &decision.choice) {
                    Some(OwnerChoice::Use(key)) => format!("use \"{}\"", key.entry_name),
                    Some(OwnerChoice::KeepCurrent) => "keep the current name".to_string(),
                    Some(OwnerChoice::Deferred) => "decide later".to_string(),
                    None => "not decided".to_string(),
                };
                println!("{}  {}  [{decision}]", one.archive_id, one.path.display());
                for (index, name) in one.candidates.iter().enumerate() {
                    println!(
                        "    {}. {}  ({})",
                        index + 1,
                        name.entry_name,
                        name.catalogue
                    );
                }
            }
            Ok(())
        }
        Some(word @ ("use" | "keep" | "later" | "ask-again")) => {
            let id = game(words.get(1).copied())?;
            let mut db = Database::open_or_create(&path)?;
            let Some(saved) = db.name_candidates(id)? else {
                return Err(format!("No names are saved for game {id}.").into());
            };
            let done = match word {
                "ask-again" => db.clear_name_decision(id)?,
                "keep" => db.set_name_decision(id, OwnerChoice::KeepCurrent)?,
                "later" => db.set_name_decision(id, OwnerChoice::Deferred)?,
                _ => {
                    let n: usize = words.get(2).ok_or(USAGE)?.parse().map_err(|_| USAGE)?;
                    let name = n
                        .checked_sub(1)
                        .and_then(|index| saved.candidates.get(index))
                        .ok_or_else(|| format!("Game {id} has no name number {n}."))?;
                    db.set_name_decision(id, OwnerChoice::Use(name.key()))?
                }
            };
            println!(
                "{}",
                if done {
                    "Saved. No game was changed."
                } else {
                    "Nothing to change."
                }
            );
            Ok(())
        }
        Some(_) => Err(USAGE.into()),
    }
}
