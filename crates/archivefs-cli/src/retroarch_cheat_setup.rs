use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use archivefs_core::cheat_finder::{cht_add, native_export, running_guard};
use archivefs_core::default_database_path;
use archivefs_core::emulator_environment::HostReadOnlyFilesystem;
use archivefs_core::emulator_environment::retroarch::{
    DiscoveryEnvironment, ProfileKind, ProfileScope,
};
use archivefs_core::patch_manager::{
    CHEAT_INSTALL_RUNS_DIRECTORY_NAME, RetroArchCheatSetupDiscovery, RetroArchCheatSetupError,
    RetroArchCheatSetupPlan, RetroArchCheatSetupProfile, RetroArchCheatSetupResult,
    build_retroarch_cheat_setup_plan, discover_retroarch_cheat_setup_profiles,
    resolve_retroarch_cheat_setup_profile,
};

use crate::retroarch_cheat_sources::{SourceOptions, fetch_source};

#[derive(Debug)]
struct SetupCliOptions {
    catalogue_path: PathBuf,
    source_id: Option<String>,
    source_result: Option<archivefs_core::patch_manager::CheatSourceFetchResult>,
    source_options: Option<SourceOptions>,
    profile_id: Option<String>,
    dry_run: bool,
    yes: bool,
    json: bool,
    /// The core whose cheat files are added to.
    core: String,
    database_path: PathBuf,
    configuration_path: Option<PathBuf>,
}

pub fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let mut options = parse_options(args)?;
    if let (Some(source_id), Some(source_options)) = (&options.source_id, &options.source_options) {
        match fetch_source(source_id, source_options) {
            Ok(result) => {
                options.catalogue_path = source_options
                    .cache_root
                    .join(&result.source.source_id)
                    .join("snapshots")
                    .join(&result.manifest.archive_sha256)
                    .join(&result.manifest.catalogue_relative_path);
                options.source_result = Some(result);
            }
            Err(error) => {
                if options.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "schema_version": 1,
                            "status": "failed",
                            "operation": "source_retrieval",
                            "source_id": source_id,
                            "error": error,
                        }))?
                    );
                }
                return Err(Box::new(error));
            }
        }
    }
    let filesystem = HostReadOnlyFilesystem;
    let environment = DiscoveryEnvironment::from_process_environment();
    let discovery = match discover_retroarch_cheat_setup_profiles(
        &filesystem,
        &environment,
        options.configuration_path.as_deref(),
    ) {
        Ok(discovery) => discovery,
        Err(error) => return fail(&options, None, error),
    };

    let selected = if let Some(profile_id) = options.profile_id.as_deref() {
        match resolve_retroarch_cheat_setup_profile(&discovery, Some(profile_id)) {
            Ok(profile) => Some(profile),
            Err(error) => return fail(&options, Some(&discovery), error),
        }
    } else {
        let eligible = discovery
            .profiles
            .iter()
            .filter(|profile| profile.eligible)
            .cloned()
            .collect::<Vec<_>>();
        match eligible.len() {
            0 => {
                return fail(
                    &options,
                    Some(&discovery),
                    RetroArchCheatSetupError::new(
                        "no_eligible_profiles",
                        "no discovered RetroArch profile has a safe, resolved cheats destination",
                    ),
                );
            }
            1 => Some(eligible[0].clone()),
            _ if options.json || options.dry_run || !io::stdin().is_terminal() => {
                return fail(
                    &options,
                    Some(&discovery),
                    RetroArchCheatSetupError::new(
                        "profile_selection_required",
                        format!(
                            "{} eligible profiles were found; pass --profile with one exact profile ID",
                            eligible.len()
                        ),
                    ),
                );
            }
            _ => {
                print_profile_choices(&eligible);
                let stdin = io::stdin();
                let mut locked = stdin.lock();
                match select_profile_from_reader(&eligible, &mut locked)? {
                    Some(profile) => Some(profile),
                    None => {
                        println!("\nSetup cancelled. No changes were made.");
                        return Ok(());
                    }
                }
            }
        }
    };
    let selected = selected.ok_or("profile selection ended without a selected profile")?;

    let data_directory = default_database_path()?
        .parent()
        .ok_or("could not determine the EmuWiz data directory")?
        .to_path_buf();
    let plan = match build_retroarch_cheat_setup_plan(
        &filesystem,
        &discovery,
        &selected,
        &options.catalogue_path,
        &options.database_path,
        &data_directory.join(CHEAT_INSTALL_RUNS_DIRECTORY_NAME),
        true,
    ) {
        Ok(plan) => plan,
        Err(error) => return fail(&options, Some(&discovery), error),
    };

    add_for_core(&options, &discovery, &plan, &data_directory)
}

/// The catalogue's cheats go into the file the core reads for each game, beside
/// the cheats already there, and RetroArch finds them by itself.
fn add_for_core(
    options: &SetupCliOptions,
    discovery: &RetroArchCheatSetupDiscovery,
    plan: &RetroArchCheatSetupPlan,
    data_directory: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use archivefs_core::launch::{libretro_probe::CurrentExecutableLauncher, platform_map};
    let core = options.core.as_str();
    let no_core = || {
        format!(
            "this RetroArch has no core \"{core}\"; give the name of its file without \
             _libretro.so, for example genesis_plus_gx"
        )
    };
    let id = &plan.selected_profile.profile_id;
    let file = discovery.core_file(id, core).ok_or_else(no_core)?;
    let info = (discovery.environment.profiles.iter())
        .flat_map(|profile| &profile.cores)
        .find(|found| Path::new(&found.full_path.display) == file)
        .map(|found| &found.info)
        .ok_or_else(no_core)?;
    let name = native_export::core_own_name(&file, &CurrentExecutableLauncher)?;
    let database = archivefs_core::Database::open_read_only(&options.database_path)?;
    let games: std::collections::HashMap<i64, PathBuf> = (database.load_archives()?.into_iter())
        .filter(|game| {
            game.platform.as_deref().is_some_and(|platform| {
                platform_map::retroarch_platform_matches(
                    info,
                    archivefs_core::patch_manager::canonical_cheat_platform(platform)
                        .unwrap_or(platform),
                )
            })
        })
        .map(|game| (game.id, game.absolute_path))
        .collect();
    let run = |write: Option<cht_add::Write>| {
        cht_add::add_for_core(
            &plan.installer_entries,
            &|game| games.get(&game).cloned(),
            &plan.destination_root,
            &name,
            write,
        )
    };
    let mut files = run(None);
    let writes = files.iter().filter(|file| !file.added.is_empty()).count();
    if !options.json {
        if let Some(source) = &options.source_result {
            println!(
                "Cheats from {} ({}), archive SHA-256 {}",
                source.source.display_name,
                source.source.download_url,
                source.manifest.archive_sha256
            );
            for warning in &source.warnings {
                println!("  warning: {warning}");
            }
        }
        for warning in &plan.warnings {
            println!("Warning: {} ({})", warning.detail, warning.code);
        }
        println!(
            "RetroArch folder for the {name} core: {}",
            plan.destination_root.join(&name).display()
        );
        print!("{}", format_additions(&files));
        println!("\nGames that would get new cheats: {writes}. Cheats already there are kept.");
    }
    let apply = if writes == 0 || options.dry_run || (options.json && !options.yes) {
        false
    } else {
        options.yes || confirm_from_reader(&mut io::stdin().lock())?
    };
    if apply {
        files = run(Some((data_directory, &running_guard::retroarch_idle)));
    }
    let refused = apply && files.iter().any(|file| file.refused.is_some());
    if options.json {
        let status = match (apply, refused) {
            (false, _) => "preview",
            (true, false) => "applied",
            (true, true) => "failed",
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": SETUP_RESULT_SCHEMA_VERSION,
                "status": status,
                "core": core,
                "core_folder": name,
                "warnings": plan.warnings,
                "files": files,
            }))?
        );
    } else if apply {
        println!("\nResult");
        print!("{}", format_additions(&files));
        println!(
            "\nPlay the game with the {name} core. If a cheat does not start by itself, press F1, \
             choose Quick Menu, then Cheats, switch it on and choose Apply Changes."
        );
    } else {
        println!("\nNo changes were made.");
    }
    if refused {
        return Err("retroarch-cheat-setup: some cheat files were left as they were".into());
    }
    Ok(())
}

/// Lists the cheats earlier versions replaced or put in a folder RetroArch does
/// not read; `--yes` adds them to the file it reads, beside what is there.
pub fn recover(mut args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    use archivefs_core::launch::libretro_probe::CurrentExecutableLauncher;
    let json = extract_flag(&mut args, "--json");
    let yes = extract_flag(&mut args, "--yes");
    if !args.is_empty() {
        return Err("retroarch-cheat-recover accepts only --yes and --json".into());
    }
    let data_directory = default_database_path()?
        .parent()
        .ok_or("could not determine the EmuWiz data directory")?
        .to_path_buf();
    let discovery = discover_retroarch_cheat_setup_profiles(
        &HostReadOnlyFilesystem,
        &DiscoveryEnvironment::from_process_environment(),
        None,
    )?;
    let own_folder = |root: &Path, folder: &str| {
        let core = (discovery.profiles.iter())
            .filter(|profile| {
                (profile.cheat_destination_root.as_ref())
                    .is_some_and(|now| !now.lossy && Path::new(&now.display) == root)
            })
            .find_map(|profile| discovery.core_file(&profile.profile_id, folder))?;
        native_export::core_own_name(&core, &CurrentExecutableLauncher).ok()
    };
    let (lost, notes) = cht_add::lost_cheats(&data_directory, &own_folder);
    let mut shown = Vec::new();
    let mut refused = false;
    for one in &lost {
        let names: Vec<String> = one.cheats.iter().map(cht_add::named).collect();
        let now: Vec<String> = one.now.iter().map(cht_add::named).collect();
        let done =
            yes.then(|| cht_add::bring_back(one, &data_directory, &running_guard::retroarch_idle));
        refused |= matches!(done, Some(Err(_)));
        if !json {
            println!("{}", one.place.path().display());
            println!(
                "  {}: {}",
                if one.misplaced {
                    "in a folder RetroArch does not read"
                } else {
                    "replaced by an earlier EmuWiz"
                },
                names.join(", ")
            );
            println!("  kept in: {}", one.backup.display());
            println!("  in the file now, all kept: {}", or_none(&now));
            match &done {
                Some(Ok((_, run))) => println!("  added; undo: in EmuWiz's History, run {run}"),
                Some(Err(why)) => println!("  not added: {why}"),
                None => {}
            }
        }
        shown.push(serde_json::json!({
            "file": one.place.path().display().to_string(),
            "kept_in": one.backup.display().to_string(),
            "misplaced": one.misplaced,
            "cheats": names,
            "in_the_file_now": now,
            "run_id": done.as_ref().and_then(|done| Some(&done.as_ref().ok()?.1)),
            "refused": done.as_ref().and_then(|done| done.as_ref().err()),
        }));
    }
    if json {
        let all = serde_json::json!({"applied": yes, "files": shown, "notes": notes});
        println!("{}", serde_json::to_string_pretty(&all)?);
    } else {
        notes.iter().for_each(|note| println!("{note}"));
        if lost.is_empty() {
            println!("There are no cheats to bring back.");
        } else if !yes {
            println!("Nothing was changed. Run it again with --yes to add them.");
        }
    }
    if refused {
        return Err("retroarch-cheat-recover: some cheats were not added".into());
    }
    Ok(())
}

/// 2: `core_folder` and one entry per cheat file, instead of the installer's run.
const SETUP_RESULT_SCHEMA_VERSION: u32 = 2;

/// Said by `retroarch-cheat-install`, which knows no core.
pub const SYSTEM_FOLDER_NOTE: &str = "this command puts new files in a folder named after the \
     game's system. RetroArch does not look there by itself: load them in RetroArch under Quick \
     Menu, Cheats, Load Cheat File. For cheats RetroArch finds by itself, use \
     retroarch-cheat-setup with --core.";

fn or_none(names: &[String]) -> String {
    if names.is_empty() {
        return "none".into();
    }
    names.join(", ")
}

fn parse_options(mut args: Vec<String>) -> Result<SetupCliOptions, Box<dyn std::error::Error>> {
    let json = extract_flag(&mut args, "--json");
    let dry_run = extract_flag(&mut args, "--dry-run");
    let yes = extract_flag(&mut args, "--yes");
    // Accepted from older scripts: adding to a file is now what always happens.
    if extract_flag(&mut args, "--replace-different") {
        eprintln!(
            "--replace-different is no longer needed: cheats are always added beside the ones \
             already there."
        );
    }
    let profile_id = extract_value(&mut args, "--profile")?;
    let database_path = extract_value(&mut args, "--database")?
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(default_database_path)?;
    let configuration_path = extract_value(&mut args, "--config")?.map(PathBuf::from);
    let core = extract_value(&mut args, "--core")?;
    let source_id = extract_value(&mut args, "--source")?;
    let force_refresh = extract_flag(&mut args, "--force-refresh");
    let offline = extract_flag(&mut args, "--offline");
    let expected_sha256 = extract_value(&mut args, "--expected-sha256")?;
    let cache_root = extract_value(&mut args, "--cache-root")?
        .map(PathBuf::from)
        .unwrap_or(archivefs_core::patch_manager::default_cheat_source_cache_root()?);
    let max_download_bytes = extract_value(&mut args, "--max-download-bytes")?
        .map(|value| value.parse::<u64>())
        .transpose()
        .map_err(|_| "--max-download-bytes requires a positive integer")?;
    if max_download_bytes == Some(0) {
        return Err("--max-download-bytes must be greater than zero".into());
    }
    if source_id.is_some() == (args.len() == 1) {
        return Err("retroarch-cheat-setup requires exactly one local catalogue path or --source <source-id>, never both".into());
    }
    if source_id.is_none()
        && (force_refresh || offline || expected_sha256.is_some() || max_download_bytes.is_some())
    {
        return Err("retrieval options require --source <source-id>".into());
    }
    if source_id.is_some() && !args.is_empty() {
        return Err("a local catalogue path cannot be combined with --source".into());
    }
    let core = core.ok_or(
        "retroarch-cheat-setup requires --core <core>, the core you play these games with, for \
         example --core genesis_plus_gx. RetroArch only finds a cheat file by itself in the folder \
         of the core that runs the game. Nothing was changed.",
    )?;
    let catalogue_path = args.first().map(PathBuf::from).unwrap_or_default();
    let source_options = source_id.as_ref().map(|_| SourceOptions {
        json,
        force_refresh,
        offline,
        expected_sha256,
        cache_root,
        max_download_bytes,
    });
    Ok(SetupCliOptions {
        catalogue_path,
        source_id,
        source_result: None,
        source_options,
        profile_id,
        dry_run,
        yes,
        json,
        core,
        database_path,
        configuration_path,
    })
}

fn extract_flag(args: &mut Vec<String>, flag: &str) -> bool {
    let present = args.iter().any(|argument| argument == flag);
    args.retain(|argument| argument != flag);
    present
}

fn extract_value(
    args: &mut Vec<String>,
    flag: &str,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let positions = args
        .iter()
        .enumerate()
        .filter_map(|(index, value)| (value == flag).then_some(index))
        .collect::<Vec<_>>();
    if positions.len() > 1 {
        return Err(format!("{flag} may be specified only once").into());
    }
    let Some(position) = positions.first().copied() else {
        return Ok(None);
    };
    if position + 1 >= args.len() || args[position + 1].starts_with("--") {
        return Err(format!("{flag} requires a value").into());
    }
    let value = args.remove(position + 1);
    args.remove(position);
    Ok(Some(value))
}

fn fail(
    options: &SetupCliOptions,
    discovery: Option<&RetroArchCheatSetupDiscovery>,
    error: RetroArchCheatSetupError,
) -> Result<(), Box<dyn std::error::Error>> {
    if options.json {
        let result = RetroArchCheatSetupResult::failed(
            discovery,
            &options.catalogue_path,
            &options.database_path,
            error.clone(),
        );
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        eprintln!(
            "RetroArch profile\n  Setup cannot continue: {}",
            error.detail
        );
        if let Some(discovery) = discovery {
            print_discovered_profiles(discovery);
        }
        eprintln!(
            "\nNext steps\n  Check that RetroArch has been launched once, its config is readable, and cheat_database_path is an absolute safe path."
        );
    }
    Err(error.into())
}

fn print_discovered_profiles(discovery: &RetroArchCheatSetupDiscovery) {
    for profile in &discovery.profiles {
        eprintln!(
            "  {} [{} / {}] {}",
            profile.profile_id,
            profile_kind(profile.installation_type),
            profile_scope(profile.scope),
            if profile.eligible {
                "eligible"
            } else {
                "ineligible"
            }
        );
        eprintln!("    config: {}", profile.configuration_path.display);
        if let Some(destination) = &profile.cheat_destination_root {
            eprintln!("    cheats: {}", destination.display);
        }
        for blocker in &profile.blockers {
            eprintln!("    blocked: {} ({})", blocker.detail, blocker.code);
        }
    }
}

fn print_profile_choices(profiles: &[RetroArchCheatSetupProfile]) {
    println!(
        "RetroArch profile\n  More than one usable profile was found. Select one; no default is assumed.\n"
    );
    for (index, profile) in profiles.iter().enumerate() {
        println!(
            "  {}. {} ({})\n     ID: {}\n     config: {}\n     cheats: {}",
            index + 1,
            profile_kind(profile.installation_type),
            profile_scope(profile.scope),
            profile.profile_id,
            profile.configuration_path.display,
            profile
                .cheat_destination_root
                .as_ref()
                .map(|path| path.display.as_str())
                .unwrap_or("unresolved")
        );
    }
}

fn select_profile_from_reader<R: BufRead>(
    profiles: &[RetroArchCheatSetupProfile],
    reader: &mut R,
) -> io::Result<Option<RetroArchCheatSetupProfile>> {
    loop {
        print!("\nSelect profile number, or 'q' to cancel: ");
        io::stdout().flush()?;
        let mut input = String::new();
        if reader.read_line(&mut input)? == 0 {
            return Ok(None);
        }
        let input = input.trim();
        if input.eq_ignore_ascii_case("q") || input.eq_ignore_ascii_case("cancel") {
            return Ok(None);
        }
        if let Ok(number) = input.parse::<usize>()
            && let Some(profile) = number.checked_sub(1).and_then(|index| profiles.get(index))
        {
            return Ok(Some(profile.clone()));
        }
        println!("Please enter a listed number or 'q'.");
    }
}

fn confirm_from_reader<R: BufRead>(reader: &mut R) -> io::Result<bool> {
    print!("  Confirm [yes/no]: ");
    io::stdout().flush()?;
    let mut input = String::new();
    if reader.read_line(&mut input)? == 0 {
        return Ok(false);
    }
    Ok(input.trim().eq_ignore_ascii_case("yes"))
}

/// What happened to the cheat files that were there already.
pub(crate) fn format_additions(added: &[cht_add::FileAddition]) -> String {
    let mut text = String::new();
    for file in added {
        text.push_str(&format!("\n{}\n", file.destination.display()));
        if let Some(why) = &file.refused {
            text.push_str(&format!("  not changed: {why}\n"));
            continue;
        }
        text.push_str(&format!(
            "  added: {} | already there: {} | kept: {}\n",
            file.added.len(),
            file.already_there.len(),
            file.kept
        ));
        for name in &file.name_taken {
            text.push_str(&format!(
                "  left out: \"{name}\" (your file has a different cheat of that name)\n"
            ));
        }
        if let Some(run) = &file.run_id {
            text.push_str(&format!("  undo: in EmuWiz's History, run {run}\n"));
        }
    }
    text
}

fn profile_kind(kind: ProfileKind) -> &'static str {
    match kind {
        ProfileKind::Native => "native",
        ProfileKind::AppImage => "AppImage/portable",
        ProfileKind::Flatpak => "Flatpak",
    }
}

fn profile_scope(scope: ProfileScope) -> &'static str {
    match scope {
        ProfileScope::User => "user",
        ProfileScope::System => "system",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::emulator_environment::EncodedPath;
    use archivefs_core::emulator_environment::retroarch::Diagnostic;
    use archivefs_core::patch_manager::RetroArchCheatSetupProfileState;
    use std::io::Cursor;

    fn profile(id: &str) -> RetroArchCheatSetupProfile {
        RetroArchCheatSetupProfile {
            profile_id: id.to_string(),
            installation_type: ProfileKind::Native,
            scope: ProfileScope::User,
            state: RetroArchCheatSetupProfileState::Eligible,
            eligible: true,
            executable_evidence: Vec::new(),
            configuration_path: EncodedPath {
                display: "/config/retroarch.cfg".to_string(),
                lossy: false,
            },
            cheat_destination_root: Some(EncodedPath {
                display: "/cheats".to_string(),
                lossy: false,
            }),
            blockers: Vec::new(),
            diagnostics: Vec::<Diagnostic>::new(),
        }
    }

    #[test]
    fn confirmation_accepts_only_explicit_yes() {
        assert!(confirm_from_reader(&mut Cursor::new(b"yes\n")).unwrap());
        assert!(!confirm_from_reader(&mut Cursor::new(b"y\n")).unwrap());
        assert!(!confirm_from_reader(&mut Cursor::new(b"\n")).unwrap());
    }

    #[test]
    fn numbered_profile_selection_does_not_default_to_first() {
        let profiles = vec![profile("one"), profile("two")];
        assert!(
            select_profile_from_reader(&profiles, &mut Cursor::new(b"q\n"))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            select_profile_from_reader(&profiles, &mut Cursor::new(b"2\n"))
                .unwrap()
                .unwrap()
                .profile_id,
            "two"
        );
    }

    #[test]
    fn parser_supports_setup_options_without_destination_flags() {
        let options = parse_options(vec![
            "/catalogue".into(),
            "--core".into(),
            "snes9x".into(),
            "--dry-run".into(),
            "--profile".into(),
            "native-user-id".into(),
            "--database".into(),
            "/data/library.sqlite3".into(),
            "--config".into(),
            "/config/retroarch.cfg".into(),
        ])
        .unwrap();
        assert!(options.dry_run);
        assert_eq!(options.profile_id.as_deref(), Some("native-user-id"));
        assert_eq!(
            options.database_path,
            PathBuf::from("/data/library.sqlite3")
        );
    }

    #[test]
    fn parser_keeps_local_and_trusted_source_forms_unambiguous() {
        let source = parse_options(vec![
            "--source".into(),
            "libretro-buildbot-cheats".into(),
            "--core".into(),
            "snes9x".into(),
            "--offline".into(),
            "--cache-root".into(),
            "/cache".into(),
            "--dry-run".into(),
        ])
        .unwrap();
        assert_eq!(
            source.source_id.as_deref(),
            Some("libretro-buildbot-cheats")
        );
        assert!(source.source_options.unwrap().offline);
        assert!(parse_options(vec!["/catalogue".into(), "--source".into(), "id".into()]).is_err());
        assert!(parse_options(vec!["/catalogue".into(), "--offline".into()]).is_err());
        assert!(parse_options(vec![]).is_err());
        let no_core = parse_options(vec!["/catalogue".into(), "--yes".into()]).unwrap_err();
        assert!(no_core.to_string().contains("requires --core"));
    }
}
