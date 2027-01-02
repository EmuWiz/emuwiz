//! A background check saved results for some games: only those are judged
//! again, and the library on screen takes them over.
//!
//! Every check that saved anything used to have the whole library read again
//! (20 seconds for 143,000 games, for the 164 a check had named). That read is
//! still asked for whenever more than those games can have changed: the rows,
//! their systems, their folders, the recorded renames, the installed games or
//! the catalogue lists are not the ones the library on screen was read with.

use super::{
    backend,
    library::{Game, Library},
    start_page,
};
use archivefs_core::{Database, bounded_paths::PathGate};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

type Catalogues = HashMap<String, archivefs_core::dat::configured_catalogues::ConfiguredCatalogue>;

/// `held` with `games` judged again from what is saved now; `None` when the
/// whole library has to be read.
pub(super) fn renewed_now(held: &Library, games: &[i64]) -> Option<Library> {
    let started = Instant::now();
    let renewed = archivefs_core::default_database_path()
        .map_err(|_| "no library place is known")
        .and_then(|path| {
            let catalogues = archivefs_core::dat::sources::default_dat_sources_config_path()
                .map(|path| {
                    archivefs_core::dat::configured_catalogues::load_configured_catalogues(&path)
                })
                .unwrap_or_default();
            renewed(
                held,
                games,
                &path,
                &catalogues,
                &|database, unnamed, gate| {
                    // Only PlayStation packages have such a title, and finding
                    // them reads every "not in this list" result.
                    if !unnamed.iter().any(|game| {
                        archivefs_core::dat::catalogue_recognition::is_package(
                            &game.archive.absolute_path,
                        )
                    }) {
                        return HashMap::new();
                    }
                    archivefs_core::dat::title_without_read::titles_without_read_here(
                        database,
                        &catalogues,
                        gate,
                    )
                    .unwrap_or_else(|error| {
                        log::warn!("gui_v2 library: known titles were not read: {error}");
                        HashMap::new()
                    })
                },
            )
        });
    match renewed {
        Ok(library) => {
            log::info!(
                "gui_v2 library: {} checked games renewed in place, {} ms",
                games.len(),
                started.elapsed().as_millis()
            );
            Some(library)
        }
        Err(why) => {
            log::info!("gui_v2 library: read as a whole after the check: {why}");
            None
        }
    }
}

/// Finds the titles known without a read, when one of these games (judged
/// again, not verified) can have one.
type KnownTitles<'a> =
    &'a dyn Fn(
        &Database,
        &[&Game],
        &PathGate,
    ) -> HashMap<i64, archivefs_core::dat::title_without_read::TitleWithoutRead>;

/// The library a whole read would give now, when only the saved results of
/// `games` have changed since `held` was read. Says why when that is not so.
pub(super) fn renewed(
    held: &Library,
    games: &[i64],
    path: &Path,
    catalogues: &Catalogues,
    known_titles: KnownTitles<'_>,
) -> Result<Library, &'static str> {
    let unreadable = "the library could not be read";
    if !held.settled() || held.results_failed() || held.upgrade.is_some() {
        return Err("it was not complete");
    }
    let sources = held.edition_sources.as_ref().ok_or("it was not complete")?;
    if sources.database != path {
        return Err("it is another library");
    }
    if !archivefs_core::dat::configured_catalogues::same_catalogues(&sources.catalogues, catalogues)
    {
        return Err("the catalogue lists changed");
    }
    let database = Database::open_read_only(path).map_err(|_| unreadable)?;
    // Asked before and after: a scan, a rename or an Undo during this read
    // is never covered by what was read before it.
    let unchanged =
        || held.start_stamp.is_some() && start_page::stamp(path, &database) == held.start_stamp;
    let changed = "its games, systems or renames changed";
    if !unchanged() {
        return Err(changed);
    }
    let asked: HashSet<i64> = games.iter().copied().collect();
    let ids: Vec<i64> = asked.iter().copied().collect();
    let gate = PathGate::new();
    let evidence = database
        .current_dat_evidence_of_games(&ids, catalogues, &gate)
        .map_err(|_| unreadable)?;
    let mut library = held.clone();
    for id in &ids {
        let Some(&index) = library.by_id.get(id) else {
            continue;
        };
        let game = &mut library.games[index];
        // A drive that stopped answering is said for the whole folder.
        let file = game.archive.absolute_path.clone();
        if gate
            .ask(&game.archive.absolute_path, move || {
                std::fs::symlink_metadata(file).is_ok()
            })
            .is_none()
        {
            return Err("a folder did not answer");
        }
        game.forget_dat_evidence();
    }
    let verified = backend::show_dat_evidence(&mut library, evidence);
    let mut sources = (**sources).clone();
    sources.verified.retain(|id, _| !asked.contains(id));
    sources.verified.extend(verified);
    library.edition_sources = Some(std::sync::Arc::new(sources));
    let unnamed: Vec<&Game> = (ids.iter())
        .filter_map(|id| library.by_id.get(id))
        .map(|&index| &library.games[index])
        .filter(|game| game.dat_exact.is_none())
        .collect();
    let mut known = known_titles(&database, &unnamed, &gate);
    known.retain(|id, _| asked.contains(id));
    backend::show_known_titles(&mut library, known);
    backend::read_disc_sets(&mut library, &database, path, catalogues, &gate);
    library.verification = super::library::VerificationCounts::of(&library.games);
    if !unchanged() {
        return Err(changed);
    }
    Ok(library)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui_v2::dat_exact_tests::{
        Fixture, audit_and_save, catalogues, fixture, load_library, names,
    };

    /// The library as a start reads it.
    fn read(at: &Fixture) -> Library {
        let mut library = load_library(&at.db).unwrap();
        let database = Database::open_read_only(&at.db).unwrap();
        library.start_stamp = start_page::stamp(&at.db, &database);
        assert!(library.start_stamp.is_some());
        library
    }

    fn renewed(
        held: &Library,
        games: &[i64],
        path: &Path,
        lists: &Catalogues,
    ) -> Result<Library, &'static str> {
        super::renewed(held, games, path, lists, &|_, _, _| HashMap::new())
    }

    fn ids(library: &Library) -> Vec<i64> {
        library.games.iter().map(|game| game.archive.id).collect()
    }

    fn change(at: &Fixture, sql: &str) {
        let connection = rusqlite::Connection::open(&at.db).unwrap();
        assert!(connection.execute(sql, []).unwrap() > 0);
    }

    /// Everything a page can show of it.
    fn shown(library: &Library) -> String {
        let mut verified: Vec<_> = (library.edition_sources.as_ref().unwrap().verified.iter())
            .map(|(id, entries)| format!("{id} {entries:?}"))
            .collect();
        verified.sort();
        let games: Vec<_> = library.games.iter().map(|g| format!("{g:?}")).collect();
        format!(
            "{}\n{:?}\n{:?}\n{:?}\n{verified:?}",
            games.join("\n"),
            library.verification,
            library.by_platform,
            library.saved_media_sets,
        )
    }

    #[test]
    fn the_checked_games_read_as_a_whole_read_would_show_them() {
        let at = fixture(&names(6));
        let held = read(&at);
        assert_eq!(held.verification.verified, 0);
        audit_and_save(&at);
        let renewed = renewed(&held, &ids(&held), &at.db, &catalogues(&at.db).unwrap()).unwrap();
        let whole = read(&at);
        assert!(whole.verification.verified >= 6);
        assert_eq!(shown(&renewed), shown(&whole));
        assert_eq!(renewed.copy_group, whole.copy_group);
        assert_eq!(renewed.copy_of, whole.copy_of);
        assert!(renewed.settled() && renewed.same_games_as(&held));
    }

    #[test]
    fn a_title_known_without_a_read_stays_as_a_whole_read_shows_it() {
        use archivefs_core::dat::title_without_read::{SAVED_CHECKSUM_UNDATED, TitleWithoutRead};
        let at = fixture(&names(2));
        let mut held = read(&at);
        let id = |title: &str| {
            let found = held.games.iter().find(|game| game.title.starts_with(title));
            found.unwrap().archive.id
        };
        let (named, unnamed) = (id("Game 00"), id("unlisted"));
        // One title for a game the check then verifies, one that stays.
        let titles: HashMap<i64, TitleWithoutRead> = [named, unnamed]
            .map(|id| {
                let known = TitleWithoutRead {
                    title: format!("Known Title {id}"),
                    list: "A list".into(),
                    made_for: None,
                    source: SAVED_CHECKSUM_UNDATED,
                };
                (id, known)
            })
            .into();
        backend::show_known_titles(&mut held, titles.clone());
        audit_and_save(&at);
        let all = ids(&held);
        let lists = catalogues(&at.db).unwrap();
        let renewed =
            super::renewed(&held, &all, &at.db, &lists, &|_, _, _| titles.clone()).unwrap();
        let mut whole = read(&at);
        backend::show_known_titles(&mut whole, titles.clone());
        assert_eq!(shown(&renewed), shown(&whole));
        let game = |id: i64| &renewed.games[renewed.by_id[&id]];
        assert!(game(named).title_without_read.is_none());
        assert!(!game(named).search.contains("known title"));
        assert!(game(unnamed).title_without_read.is_some());
        assert_eq!(game(unnamed).search.matches("known title").count(), 1);
    }

    #[test]
    fn a_result_that_no_longer_holds_is_taken_off_again() {
        let at = fixture(&names(3));
        audit_and_save(&at);
        let held = read(&at);
        assert!(held.verification.verified >= 3);
        let gone = held.games.iter().find(|g| g.dat_exact.is_some()).unwrap();
        let gone = gone.archive.id;
        change(
            &at,
            &format!("DELETE FROM library_dat_identities WHERE archive_id = {gone}"),
        );
        let renewed = renewed(&held, &[gone], &at.db, &catalogues(&at.db).unwrap()).unwrap();
        assert_eq!(shown(&renewed), shown(&read(&at)));
        assert_eq!(
            renewed.verification.verified,
            held.verification.verified - 1
        );
    }

    #[test]
    fn only_the_named_games_are_judged_again() {
        let at = fixture(&names(4));
        let held = read(&at);
        audit_and_save(&at);
        let one = (held.games.iter())
            .find(|game| game.title.starts_with("Game 02"))
            .unwrap();
        let one = one.archive.id;
        let renewed = renewed(&held, &[one], &at.db, &catalogues(&at.db).unwrap()).unwrap();
        let verified: Vec<i64> = (renewed.games.iter())
            .filter(|game| game.dat_exact.is_some())
            .map(|game| game.archive.id)
            .collect();
        assert_eq!(verified, [one]);
    }

    #[test]
    fn a_library_somebody_else_changed_is_read_as_a_whole() {
        let at = fixture(&names(2));
        let held = read(&at);
        audit_and_save(&at);
        let lists = catalogues(&at.db).unwrap();
        for sql in [
            "UPDATE archives SET display_name = 'Renamed' WHERE id = 1",
            "UPDATE platform_assignments SET platform = 'Game Boy' WHERE archive_id = 1",
            "UPDATE archives SET last_verified_missing_at = 'now' WHERE id = 2",
        ] {
            let before = read(&at);
            assert!(renewed(&before, &[1], &at.db, &lists).is_ok());
            change(&at, sql);
            assert!(renewed(&before, &[1], &at.db, &lists).is_err(), "{sql}");
        }
        assert!(renewed(&held, &[1], &at.db, &lists).is_err());
    }

    #[test]
    fn other_lists_or_an_incomplete_library_are_read_as_a_whole() {
        let at = fixture(&names(2));
        let held = read(&at);
        let lists = catalogues(&at.db).unwrap();
        assert!(renewed(&held, &[1], &at.db, &Default::default()).is_err());
        let mut failed = held.clone();
        failed.results_failed = true;
        assert!(renewed(&failed, &[1], &at.db, &lists).is_err());
        let mut unknown = held.clone();
        unknown.start_stamp = None;
        assert!(renewed(&unknown, &[1], &at.db, &lists).is_err());
    }
}
