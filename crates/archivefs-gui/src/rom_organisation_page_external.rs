//! Which other libraries list the games a bulk rename or move would change.
//! Read only: RetroArch playlists, ES-DE gamelists and the imported RomM
//! records are read, never written, so the preview can say which entries will
//! still name the old files. Nothing here decides what is applied.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use archivefs_core::emulator_environment::es_de_metadata;
use archivefs_core::retroarch_playlist_relink as playlists;

use super::RommTitles;

/// Each previewed game's entries elsewhere, by a short label such as
/// "RetroArch playlist Favourites" or "ES-DE gamelist snes".
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ExternalListing {
    by_game: BTreeMap<PathBuf, BTreeSet<String>>,
    /// ES-DE's own folder for a platform whose proposed folder ES-DE does
    /// not read: platform id to (ES-DE's name for the system, folder name).
    /// Offered as a one-click choice in the preview; never applied here.
    pub(crate) es_de_choices: BTreeMap<String, (String, String)>,
    /// The lists could not be read in time (a drive one of them uses did not
    /// answer): whether they list these games is not known.
    pub(crate) not_checked: bool,
}

/// Said in the preview when the lists were not checked.
pub(crate) const EXTERNAL_LISTING_NOT_CHECKED: &str = "RetroArch playlists, ES-DE and RomM were not checked: a drive one of them uses did not answer. Whether they list these games is not known; preview again once it answers.";

impl ExternalListing {
    /// The listing when the lists could not be read in time.
    pub(crate) fn not_checked() -> Self {
        Self {
            not_checked: true,
            ..Self::default()
        }
    }

    /// Reads the playlists and gamelists under `home` and the RomM records
    /// for `games`. ES-DE paths are tried against ES-DE's own ROM folder
    /// (its setting, else `~/ROMs`) and the EmuWiz library folder.
    pub(crate) fn read(
        games: &BTreeSet<PathBuf>,
        home: &Path,
        library_root: Option<&Path>,
        romm: &RommTitles,
        stop: &dyn Fn() -> bool,
    ) -> Self {
        let mut listing = Self::default();
        if games.is_empty() || stop() {
            return listing;
        }
        for (game, files) in playlists::playlists_listing(&playlists::playlist_dirs(home), games) {
            for file in files {
                let name = file.file_stem().unwrap_or_default().to_string_lossy();
                listing.add(&game, format!("RetroArch playlist {name}"));
            }
        }
        if stop() {
            return listing;
        }
        let es_de = home.join("ES-DE");
        let mut rom_roots = vec![
            es_de_metadata::configured_rom_directory(&es_de).unwrap_or_else(|| home.join("ROMs")),
        ];
        rom_roots.extend(library_root.map(Path::to_path_buf));
        for (game, files) in es_de_metadata::gamelists_listing(&es_de, &rom_roots, games) {
            for file in files {
                let system = file
                    .parent()
                    .and_then(Path::file_name)
                    .unwrap_or_default()
                    .to_string_lossy();
                listing.add(&game, format!("ES-DE gamelist {system}"));
            }
        }
        if stop() {
            return listing;
        }
        // ES-DE artwork named after each game (read only).
        let media_root = archivefs_core::es_de_media_follow::media_root(home);
        let artwork_roots = archivefs_core::es_de_gamelist_relink::rom_roots(home);
        for game in games {
            if stop() {
                return listing;
            }
            let files =
                archivefs_core::es_de_media_follow::artwork_of(&media_root, &artwork_roots, game);
            if let Some(system) = files.first().and_then(|file| {
                file.strip_prefix(&media_root)
                    .ok()?
                    .components()
                    .next()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
            }) {
                listing.add(game, format!("{ES_DE_ARTWORK}{system}"));
            }
        }
        for game in games {
            if romm.lists(game) {
                listing.add(game, ROMM.to_string());
            }
        }
        listing
    }

    /// For each game whose proposed folder ES-DE does not read, the folder
    /// where ES-DE reads that platform's games, as an alternative the person
    /// may choose. Their destination is never changed here, and ES-DE's
    /// configuration is only read. Only for destinations in ES-DE's own ROM
    /// folder, when ES-DE is set up under `home`.
    pub(crate) fn add_es_de_folder_alternatives(
        &mut self,
        moves: &BTreeMap<PathBuf, PathBuf>,
        home: &Path,
    ) {
        use archivefs_core::es_de_gamelist_relink as es_de;
        let es_de_root = es_de::es_de_root(home);
        if moves.is_empty() || !es_de_root.join("gamelists").is_dir() {
            return;
        }
        let roots = es_de::rom_roots(home);
        let systems = es_de::es_de_systems(&es_de_root, &roots);
        for (game, destination) in moves {
            let Some(folder) = destination.parent() else {
                continue;
            };
            if folder
                .parent()
                .is_none_or(|parent| !roots.iter().any(|root| root == parent))
            {
                continue;
            }
            if let Some((fullname, alternative)) = es_de::es_de_alternative(&systems, folder) {
                // A choice is offered only for a folder beside the proposed
                // one whose name EmuWiz reads as one platform.
                if alternative.parent() == folder.parent()
                    && let Some(name) = alternative.file_name().and_then(|name| name.to_str())
                    && let Some(platform) =
                        archivefs_core::platform::detect::platform_for_folder_name(name)
                {
                    self.es_de_choices.insert(
                        platform.id.to_string(),
                        (fullname.to_string(), name.to_string()),
                    );
                }
                self.add(
                    game,
                    format!(
                        "{ES_DE_FOLDER}{}: ES-DE reads {fullname} games from {}",
                        folder.display(),
                        alternative.display()
                    ),
                );
            }
        }
    }

    /// For each moved game RomM lists, what RomM is predicted to do with its
    /// entry, from `cache` (EmuWiz's last import of RomM's records), in place
    /// of the general RomM line. Nothing is sent to RomM.
    pub(crate) fn add_romm_predictions(
        &mut self,
        moves: &BTreeMap<PathBuf, PathBuf>,
        cache: &archivefs_core::identity_source::cache::IdentityCache,
    ) {
        use archivefs_core::identity_source::romm::continuity::{self, Outcome};
        for prediction in continuity::predict(cache, moves) {
            let what = match prediction.outcome {
                Outcome::Continues => "keeps its entry",
                Outcome::Ambiguous => "ambiguous match, a new entry",
                Outcome::MissingHashes => "missing hashes, a new entry",
                Outcome::CrossPlatform => "moves to another platform, a new entry",
                Outcome::OutsideRomm => "outside RomM's platform folders",
                Outcome::NameTaken => "another entry had this name",
            };
            if let Some(labels) = self.by_game.get_mut(&prediction.old) {
                labels.remove(ROMM);
            }
            self.add(&prediction.old, format!("{ROMM_PREDICTED}{what}"));
        }
    }

    fn add(&mut self, game: &Path, label: String) {
        self.by_game
            .entry(game.to_path_buf())
            .or_default()
            .insert(label);
    }

    /// One line per playlist, gamelist and RomM, counting the approved games
    /// each lists. Empty when none lists any of them.
    pub(crate) fn lines(&self, approved: &BTreeSet<String>) -> Vec<String> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for (game, labels) in &self.by_game {
            if approved.contains(game.to_string_lossy().as_ref()) {
                for label in labels {
                    *counts.entry(label).or_default() += 1;
                }
            }
        }
        counts
            .into_iter()
            .map(|(label, count)| {
                let games = if count == 1 { "1 game" } else { "games" };
                let count = if count == 1 { String::new() } else { format!("{count} ") };
                if label == ROMM {
                    format!("{label}: {count}{games} (it finds the new names at its next scan of the system)")
                } else if label.starts_with(ROMM_PREDICTED) {
                    format!("{label}: {count}{games} ({ROMM_PREDICTION_NOTE})")
                } else if label.starts_with(ES_DE_FOLDER) {
                    format!("{label} ({count}{games}). {ES_DE_FOLDER_CHOICE}")
                } else if label.starts_with(ES_DE_ARTWORK) {
                    format!("{label}: {count}{games} ({ARTWORK_FOLLOWS})")
                } else if label.starts_with(RETROARCH) {
                    format!("{label}: {count}{games} ({RETROARCH_FOLLOWS})")
                } else {
                    format!("{label}: {count}{games} ({ES_DE_FOLLOWS})")
                }
            })
            .collect()
    }
}

const ROMM: &str = "RomM";
/// What RomM is predicted to do at its next scan (never confirmed here).
const ROMM_PREDICTED: &str = "RomM (predicted) ";
const ROMM_PREDICTION_NOTE: &str = "from the last import of RomM's records; nothing is sent to RomM, and History confirms it after the next import; a new entry leaves the old one, with its notes, collections and saves, missing in RomM";
const RETROARCH: &str = "RetroArch playlist ";
/// B15 (#663): RetroArch playlists follow the Apply (and its Undo).
const RETROARCH_FOLLOWS: &str =
    "updated to the new names unless RetroArch is open; a backup is kept";

/// Step 2: ES-DE gamelists follow too, within the system's ROM folder.
const ES_DE_FOLLOWS: &str = "updated to the new names unless ES-DE may be open, and moved to the new system's gamelist when the game moves to another system ES-DE has; a backup is kept";
/// B20: ES-DE's downloaded artwork is renamed with the game.
const ES_DE_ARTWORK: &str = "ES-DE artwork ";
/// A proposed folder ES-DE does not read, with the one it reads instead.
const ES_DE_FOLDER: &str = "ES-DE does not read ";
const ES_DE_FOLDER_CHOICE: &str = "Your folder is kept; ES-DE will not show these games there, and their ES-DE entries and artwork stay where they are. To use ES-DE's folder instead, press the button below; the preview is made again and nothing moves until you apply. ES-DE's settings are not changed.";
const ARTWORK_FOLLOWS: &str = "renamed with the game, and moved with it to another system ES-DE has, unless ES-DE may be open; never overwritten";

/// The heading above [`ExternalListing::lines`]: each line says whether
/// EmuWiz updates that list or leaves it naming the old file names.
pub(crate) const EXTERNAL_LISTING_HEADING: &str =
    "These list the old file names of games in this change:";

/// RomM records for tests, as RomM 5.3.1 reports them (`roms/<slug>/<file>`
/// with all three hashes), mapped to `library` (`roms` = `library`).
#[cfg(test)]
pub(crate) fn romm_test_cache(
    library: &Path,
    entries: &[(u64, u64, &str, &str)],
    imported_at: i64,
) -> archivefs_core::identity_source::cache::IdentityCache {
    use archivefs_core::identity_source::cache::{CACHE_FORMAT_VERSION, IdentityCache};
    use archivefs_core::identity_source::model::IdentityProvider;
    use archivefs_core::identity_source::path_map::{PathMapping, PathMappings, ProviderPathKind};
    use archivefs_core::identity_source::romm::normalise::{NormalisationReport, normalise_rom};
    let mappings = PathMappings::validate(
        &[PathMapping {
            provider_prefix: "roms".into(),
            archivefs_prefix: library.to_path_buf(),
            provider_aliases: Vec::new(),
        }],
        &[],
        ProviderPathKind::ProviderRelative,
    )
    .unwrap();
    let records = entries
        .iter()
        .map(|(id, platform, slug, file)| {
            let value = serde_json::json!({
                "id": id, "platform_id": platform, "platform_slug": slug,
                "platform_display_name": slug.to_uppercase(),
                "fs_path": format!("roms/{slug}"), "fs_name": file, "fs_size_bytes": 4,
                "name": "Game", "crc_hash": "4a3df3ca",
                "md5_hash": format!("{id:032x}"), "sha1_hash": format!("{id:040x}"),
            });
            let mut report = NormalisationReport::default();
            normalise_rom(&value, "server", &mappings, 1, &mut report).unwrap()
        })
        .collect();
    IdentityCache {
        format_version: CACHE_FORMAT_VERSION,
        provider: IdentityProvider::Romm,
        server_id: "server".into(),
        server_version: None,
        source_fingerprint: "test".into(),
        imported_at_unix_seconds: imported_at,
        platforms: Vec::new(),
        records,
        rejected_hashes: Vec::new(),
        unknown_platforms: Vec::new(),
        server_reported_total: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Owner msg 41 follow-up (B5): the bulk preview names the playlists and
    /// gamelists that will still list the old names, counting only the games
    /// that are ticked, and reads them without writing.
    #[test]
    fn external_listing_names_the_playlists_and_gamelists_of_ticked_games() {
        let home = tempfile::tempdir().unwrap();
        let library = home.path().join("library");
        let first = library.join("snes/First (USA).sfc");
        let second = library.join("snes/Second (USA).sfc");
        let lpl_dir = home.path().join(".config/retroarch/playlists");
        std::fs::create_dir_all(&lpl_dir).unwrap();
        let lpl = format!(
            r#"{{"items":[{{"path":"{}"}},{{"path":"{}"}}]}}"#,
            first.display(),
            second.display()
        );
        std::fs::write(lpl_dir.join("Favourites.lpl"), &lpl).unwrap();
        let gamelist = home.path().join("ES-DE/gamelists/snes/gamelist.xml");
        std::fs::create_dir_all(gamelist.parent().unwrap()).unwrap();
        std::fs::write(
            &gamelist,
            "<gameList><game><path>./First (USA).sfc</path></game></gameList>",
        )
        .unwrap();
        let games = BTreeSet::from([first.clone(), second.clone()]);

        // A RomM record without a title still lists the game.
        let romm = RommTitles::listing_for_test(&[&second]);
        let listing = ExternalListing::read(&games, home.path(), Some(&library), &romm, &|| false);
        // Cancelled: nothing is read.
        let cancelled = ExternalListing::read(&games, home.path(), Some(&library), &romm, &|| true);
        assert_eq!(cancelled, ExternalListing::default());

        let both: BTreeSet<String> = games
            .iter()
            .map(|g| g.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            listing.lines(&both),
            [
                "ES-DE gamelist snes: 1 game (updated to the new names unless ES-DE may be open, and moved to the new system's gamelist when the game moves to another system ES-DE has; a backup is kept)",
                "RetroArch playlist Favourites: 2 games (updated to the new names unless RetroArch is open; a backup is kept)",
                "RomM: 1 game (it finds the new names at its next scan of the system)",
            ]
        );
        let only_first = BTreeSet::from([first.to_string_lossy().into_owned()]);
        assert_eq!(
            listing.lines(&only_first),
            [
                "ES-DE gamelist snes: 1 game (updated to the new names unless ES-DE may be open, and moved to the new system's gamelist when the game moves to another system ES-DE has; a backup is kept)",
                "RetroArch playlist Favourites: 1 game (updated to the new names unless RetroArch is open; a backup is kept)"
            ]
        );
        assert!(listing.lines(&BTreeSet::new()).is_empty());
        assert_eq!(
            std::fs::read_to_string(lpl_dir.join("Favourites.lpl")).unwrap(),
            lpl
        );
    }

    /// Owner 2026-12-03: a proposed folder ES-DE does not read (Organise's
    /// full platform name) is shown with ES-DE's folder as an alternative;
    /// the destination itself is not changed and ES-DE's files are only read.
    #[test]
    fn a_folder_es_de_does_not_read_is_shown_with_its_es_de_folder() {
        let home = tempfile::tempdir().unwrap();
        let roms = home.path().join("ROMs");
        std::fs::create_dir_all(roms.join("snes")).unwrap();
        std::fs::create_dir_all(home.path().join("ES-DE/gamelists/snes")).unwrap();
        let game = roms.join("snes/Game.nes");
        let moves = BTreeMap::from([
            (
                game.clone(),
                roms.join("Nintendo Entertainment System/Game (USA).nes"),
            ),
            (roms.join("snes/Kept.sfc"), roms.join("snes/Kept (USA).sfc")),
        ]);
        let mut listing = ExternalListing::default();
        listing.add_es_de_folder_alternatives(&moves, home.path());
        let approved: BTreeSet<String> = moves
            .keys()
            .map(|g| g.to_string_lossy().into_owned())
            .collect();
        let lines = listing.lines(&approved);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("Nintendo Entertainment System games from"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains(&*roms.join("nes").to_string_lossy()));
        assert!(lines[0].contains("Your folder is kept"));
        assert!(!roms.join("nes").exists() && !home.path().join("ES-DE/custom_systems").exists());
    }

    /// Owner 2026-12-03 (B22): the Organise preview says, per outcome, what
    /// RomM is predicted to do, in place of the general RomM line, and
    /// labels it as a prediction.
    #[test]
    fn the_organise_preview_predicts_what_rom_m_does() {
        let library = Path::new("/lib");
        let cache = romm_test_cache(
            library,
            &[
                (1, 10, "snes", "Kept.sfc"),
                (2, 10, "snes", "Away.sfc"),
                (3, 11, "nes", "Other.nes"),
            ],
            1,
        );
        let moves = BTreeMap::from([
            (
                library.join("snes/Kept.sfc"),
                library.join("snes/Kept (USA).sfc"),
            ),
            (library.join("snes/Away.sfc"), library.join("nes/Away.nes")),
        ]);
        let mut listing = ExternalListing::default();
        for game in moves.keys() {
            listing.add(game, ROMM.to_string());
        }
        listing.add_romm_predictions(&moves, &cache);
        let approved: BTreeSet<String> = moves
            .keys()
            .map(|g| g.to_string_lossy().into_owned())
            .collect();
        let lines = listing.lines(&approved);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("RomM (predicted) keeps its entry: 1 game"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("RomM (predicted) moves to another platform"))
        );
        assert!(lines.iter().all(|l| l.contains("History confirms it")));
    }
}
