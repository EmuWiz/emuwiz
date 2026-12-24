//! A small index of the public cheat list, enough for the Museum card.
//!
//! The full parsed list (every code of every file) is hundreds of MB, so it is
//! read once, reduced to what matching needs (system, title, region, any
//! fingerprint, and the number of codes), and dropped. The reduced index is
//! saved next to the cache, tied to its snapshot folder, so the next start
//! does not read the whole list either.

use std::path::Path;

use archivefs_core::emulator_environment::EncodedPath;
use archivefs_core::patch_manager::{
    CatalogueIndexState, CheatCatalogueFormat, CheatCatalogueSnapshot, CheatGameRecord,
};
use serde::{Deserialize, Serialize};

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Row {
    name: String,
    platform: Option<String>,
    region: Option<String>,
    revision: Option<String>,
    identifier: Option<String>,
    content_hash: Option<String>,
    emulator: Option<String>,
    cheat_count: usize,
    enabled_by_default: usize,
    path: String,
    path_lossy: bool,
    file_hash: Option<String>,
    complete: bool,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    /// The snapshot folder this was built from.
    root: String,
    complete: bool,
    index_state: u8,
    total_candidate_files: usize,
    rows: Vec<Row>,
}

/// The snapshot with everything matching does not read removed: the codes,
/// per-file warnings and exclusion lists.
pub(super) fn slim(mut snapshot: CheatCatalogueSnapshot) -> CheatCatalogueSnapshot {
    snapshot.excluded_entries = Vec::new();
    snapshot.diagnostics = Vec::new();
    for record in &mut snapshot.games {
        record.cheats = Vec::new();
        record.parsing_diagnostics = Vec::new();
    }
    snapshot.games.shrink_to_fit();
    snapshot
}

fn state_code(state: CatalogueIndexState) -> u8 {
    match state {
        CatalogueIndexState::Complete => 0,
        CatalogueIndexState::UsablePartial => 1,
        CatalogueIndexState::Incomplete => 2,
    }
}

fn state_of(code: u8) -> Option<CatalogueIndexState> {
    Some(match code {
        0 => CatalogueIndexState::Complete,
        1 => CatalogueIndexState::UsablePartial,
        2 => CatalogueIndexState::Incomplete,
        _ => return None,
    })
}

/// Saves a slimmed snapshot. Only the `.cht` directory format is saved; any
/// failure just means the next start reads the list again.
pub(super) fn save(file: &Path, root: &Path, snapshot: &CheatCatalogueSnapshot) {
    if snapshot
        .games
        .iter()
        .any(|r| r.format != CheatCatalogueFormat::RetroarchChtDirectory)
    {
        return;
    }
    let saved = Saved {
        version: VERSION,
        root: root.to_string_lossy().into_owned(),
        complete: snapshot.complete,
        index_state: state_code(snapshot.index_state),
        total_candidate_files: snapshot.total_candidate_files,
        rows: snapshot
            .games
            .iter()
            .map(|r| Row {
                name: r.source_game_name.clone(),
                platform: r.source_platform.clone(),
                region: r.source_region.clone(),
                revision: r.source_revision.clone(),
                identifier: r.source_identifier.clone(),
                content_hash: r.source_content_hash.clone(),
                emulator: r.target_emulator.clone(),
                cheat_count: r.cheat_count,
                enabled_by_default: r.enabled_by_default_count,
                path: r.source_file_path.display.clone(),
                path_lossy: r.source_file_path.lossy,
                file_hash: r.source_file_hash.clone(),
                complete: r.parsing_complete,
            })
            .collect(),
    };
    let Ok(bytes) = serde_json::to_vec(&saved) else {
        return;
    };
    let Some(dir) = file.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let temp = file.with_extension("tmp");
    if std::fs::write(&temp, bytes).is_ok() && std::fs::rename(&temp, file).is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

/// The saved index for exactly this snapshot folder, if present and intact.
pub(super) fn load(file: &Path, root: &Path) -> Option<CheatCatalogueSnapshot> {
    let saved: Saved = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    if saved.version != VERSION || saved.root != root.to_string_lossy() {
        return None;
    }
    let games = saved
        .rows
        .into_iter()
        .map(|r| CheatGameRecord {
            source_game_name: r.name,
            source_platform: r.platform,
            source_region: r.region,
            source_revision: r.revision,
            source_identifier: r.identifier,
            source_content_hash: r.content_hash,
            target_emulator: r.emulator,
            cheat_count: r.cheat_count,
            cheats: Vec::new(),
            enabled_by_default_count: r.enabled_by_default,
            source_file_path: EncodedPath {
                display: r.path,
                lossy: r.path_lossy,
            },
            source_file_hash: r.file_hash,
            format: CheatCatalogueFormat::RetroarchChtDirectory,
            parsing_complete: r.complete,
            parsing_diagnostics: Vec::new(),
        })
        .collect();
    Some(CheatCatalogueSnapshot {
        format_version: archivefs_core::patch_manager::CHEAT_CATALOGUE_FORMAT_VERSION,
        source_name: "trusted-catalogue".to_string(),
        source_root: EncodedPath {
            display: saved.root,
            lossy: false,
        },
        read_only: true,
        complete: saved.complete,
        index_state: state_of(saved.index_state)?,
        total_candidate_files: saved.total_candidate_files,
        games,
        excluded_entries: Vec::new(),
        diagnostics: Vec::new(),
    })
}
