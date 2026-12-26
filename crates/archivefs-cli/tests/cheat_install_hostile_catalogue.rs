//! The file is not named `retroarch_...`: the check for a running RetroArch
//! goes by program name and would take this test program for one.
//!
//! Executed in CI and locally (Hard Job #3 Part 2). The same scenarios were
//! executed against the baseline CLI binary (09bb453) during Night Watch with
//! the shell repro in regressions/D7_repro_install.sh, where they failed.
//!
//! Asserts:
//!  * D7-01: installing from a JSON manifest must not write the manifest's raw
//!    JSON bytes as `<game>.cht`; the written file must be a RetroArch .cht
//!    document that mentions only that game's cheats (or the entry must be
//!    refused). Fails at baseline: file bytes == manifest bytes.
//!  * D7-02: the path written must equal the previewed `proposed_destination_path`;
//!    names with leading/trailing whitespace or control characters must not
//!    produce a different (unreviewed) file name. Fails at baseline:
//!    ` Beta Run (USA).cht` and `Alpha Quest (USA)\n.cht` are written while the
//!    preview showed the trimmed names.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        for sub in [
            "home",
            "config/emuwiz",
            "data",
            "cache",
            "state",
            "tmp",
            "lib/snes",
            "mnt",
        ] {
            fs::create_dir_all(root.join(sub)).unwrap();
        }
        fs::write(
            root.join("config/emuwiz/config.toml"),
            format!(
                "mount_root = {:?}\nratarmount_bin = \"ratarmount\"\n\n[[source]]\npath = {:?}\nenabled = true\n",
                root.join("mnt"),
                root.join("lib/snes")
            ),
        )
        .unwrap();
        Env { _dir: dir, root }
    }
    fn cli(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_emuwiz-cli"));
        let r = &self.root;
        c.env("HOME", r.join("home"))
            .env("XDG_CONFIG_HOME", r.join("config"))
            .env("XDG_DATA_HOME", r.join("data"))
            .env("XDG_CACHE_HOME", r.join("cache"))
            .env("XDG_STATE_HOME", r.join("state"))
            .env("TMPDIR", r.join("tmp"))
            .current_dir(r);
        // These tests place the configuration through the XDG folders. A
        // caller's EMUWIZ_* folders (set when the tests themselves are run
        // in an isolated profile) take precedence over XDG in the program,
        // so the child must not inherit them.
        for inherited in EMUWIZ_FOLDER_VARIABLES {
            c.env_remove(inherited);
        }
        c
    }
}

const EMUWIZ_FOLDER_VARIABLES: [&str; 3] = [
    "EMUWIZ_CONFIG_HOME",
    "EMUWIZ_DATA_HOME",
    "EMUWIZ_CACHE_HOME",
];

/// The child `emuwiz-cli` is started with the EMUWIZ_* folder variables
/// explicitly removed, whatever the environment the tests run in, and with
/// the XDG folders of the test's own temporary profile.
#[test]
fn the_child_never_inherits_the_callers_emuwiz_folders() {
    let env = Env::new();
    let command = env.cli();
    let set: Vec<(String, Option<String>)> = command
        .get_envs()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.map(|value| value.to_string_lossy().into_owned()),
            )
        })
        .collect();
    for variable in EMUWIZ_FOLDER_VARIABLES {
        assert!(
            set.contains(&(variable.to_string(), None)),
            "{variable} is not removed for the child: {set:?}"
        );
    }
    let config = env.root.join("config").to_string_lossy().into_owned();
    assert!(set.contains(&("XDG_CONFIG_HOME".to_string(), Some(config))));
}

fn crc32(b: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &x in b {
        crc ^= u32::from(x);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Minimal single-member stored ZIP (no compression), enough for library-scan.
fn write_stored_zip(path: &Path, member: &str, data: &[u8]) {
    let name = member.as_bytes();
    let crc = crc32(data);
    let mut z = Vec::new();
    z.extend(0x0403_4b50u32.to_le_bytes());
    z.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    z.extend(crc.to_le_bytes());
    z.extend((data.len() as u32).to_le_bytes());
    z.extend((data.len() as u32).to_le_bytes());
    z.extend((name.len() as u16).to_le_bytes());
    z.extend(0u16.to_le_bytes());
    z.extend(name);
    z.extend(data);
    let cd = z.len() as u32;
    z.extend(0x0201_4b50u32.to_le_bytes());
    z.extend([20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    z.extend(crc.to_le_bytes());
    z.extend((data.len() as u32).to_le_bytes());
    z.extend((data.len() as u32).to_le_bytes());
    z.extend((name.len() as u16).to_le_bytes());
    z.extend([0u8; 12]);
    z.extend(0u32.to_le_bytes());
    z.extend(name);
    let cd_len = z.len() as u32 - cd;
    z.extend(0x0605_4b50u32.to_le_bytes());
    z.extend([0, 0, 0, 0, 1, 0, 1, 0]);
    z.extend(cd_len.to_le_bytes());
    z.extend(cd.to_le_bytes());
    z.extend(0u16.to_le_bytes());
    fs::write(path, z).unwrap();
}

fn library(env: &Env, titles: &[&str]) {
    for t in titles {
        let mut rom = vec![0u8; 0x8000];
        rom.extend(t.as_bytes());
        write_stored_zip(
            &env.root.join(format!("lib/snes/{t}.zip")),
            &format!("{t}.sfc"),
            &rom,
        );
    }
    let out = env.cli().arg("library-scan").output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn manifest(env: &Env, names: &[&str]) -> PathBuf {
    let games: Vec<_> = names
        .iter()
        .map(|n| {
            serde_json::json!({
                "game_name": n,
                "platform": "Nintendo - Super Nintendo Entertainment System",
                "cheats": [{"code": "7E0000:FF", "description": format!("only for {}", n.trim())}]
            })
        })
        .collect();
    let path = env.root.join("manifest.json");
    fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({"source_name": "t", "games": games})).unwrap(),
    )
    .unwrap();
    path
}

fn install_json(env: &Env, catalogue: &Path, dest: &Path) -> serde_json::Value {
    let out = env
        .cli()
        .args(["retroarch-cheat-install"])
        .arg(catalogue)
        .arg("--cheat-destination-root")
        .arg(dest)
        .args(["--yes", "--json"])
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).expect("install --json output")
}

#[test]
fn manifest_install_writes_a_per_game_cht_document_not_the_manifest() {
    let env = Env::new();
    library(&env, &["Alpha Quest (USA)", "Delta (USA)"]);
    let m = manifest(&env, &["Alpha Quest (USA)", "Delta (USA)"]);
    let dest = env.root.join("dest");
    let run = install_json(&env, &m, &dest);
    let manifest_bytes = fs::read(&m).unwrap();
    for entry in run["entries"].as_array().unwrap() {
        if entry["applied"] != true {
            continue;
        }
        let path = PathBuf::from(entry["destination_path"]["display"].as_str().unwrap());
        let written = fs::read(&path).unwrap();
        assert_ne!(
            written,
            manifest_bytes,
            "D7-01: raw manifest JSON written as {}",
            path.display()
        );
        let text = String::from_utf8(written).unwrap();
        assert!(
            text.lines().any(|line| line.starts_with("cheats = ")),
            "D7-01: not a .cht document: {text:.80}"
        );
        assert!(
            !text.trim_start().starts_with('{'),
            "D7-01: raw JSON written: {text:.80}"
        );
        let other = if path.ends_with("Delta (USA).cht") {
            "Alpha Quest"
        } else {
            "Delta"
        };
        assert!(
            !text.contains(other),
            "D7-01: another game's cheats leaked into {}",
            path.display()
        );
    }
}

#[test]
fn installed_path_equals_previewed_path_for_whitespace_and_control_names() {
    let env = Env::new();
    library(
        &env,
        &["Beta Run (USA)", "Alpha Quest (USA)", "Gamma (USA)"],
    );
    let m = manifest(
        &env,
        &[" Beta Run (USA)", "Alpha Quest (USA)\n", "Gamma (USA)\u{1}"],
    );
    let dest = env.root.join("dest");
    let preview = env
        .cli()
        .arg("retroarch-cheat-catalogue")
        .arg(&m)
        .arg("--cheat-destination-root")
        .arg(&dest)
        .arg("--json")
        .output()
        .unwrap();
    let preview: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    let previewed: Vec<String> = preview["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| {
            e["staging_plan"]["proposed_destination_path"]["display"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    let run = install_json(&env, &m, &dest);
    for entry in run["entries"].as_array().unwrap() {
        if entry["applied"] != true {
            continue;
        }
        let written = entry["destination_path"]["display"].as_str().unwrap();
        assert!(
            previewed.iter().any(|p| p == written),
            "D7-02: wrote unreviewed path {written:?}; preview had {previewed:?}"
        );
        assert!(
            !written.chars().any(char::is_control),
            "D7-02: control character in written name {written:?}"
        );
    }
}

type CheatSpec<'a> = (&'a str, Option<&'a str>);
type GameSpec<'a> = (&'a str, &'a [CheatSpec<'a>]);

fn manifest_with_codes(env: &Env, games: &[GameSpec<'_>]) -> PathBuf {
    let games: Vec<_> = games
        .iter()
        .map(|(name, cheats)| {
            let cheats: Vec<_> = cheats
                .iter()
                .map(|(description, code)| match code {
                    Some(code) => serde_json::json!({"description": description, "code": code}),
                    None => serde_json::json!({"description": description}),
                })
                .collect();
            serde_json::json!({
                "game_name": name,
                "platform": "Nintendo - Super Nintendo Entertainment System",
                "cheats": cheats
            })
        })
        .collect();
    let path = env.root.join("manifest-codes.json");
    fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({"source_name": "t", "games": games})).unwrap(),
    )
    .unwrap();
    path
}

/// Owner decision 2026-11-06: only cheats with a code are installed; a
/// description-only game is reported as skipped (never installed, never a
/// misleading success) and a mixed game installs only its coded cheat.
#[test]
fn description_only_games_are_skipped_and_mixed_games_install_only_coded_cheats() {
    let env = Env::new();
    library(&env, &["Alpha Quest (USA)", "Beta Run (USA)"]);
    let m = manifest_with_codes(
        &env,
        &[
            (
                "Alpha Quest (USA)",
                &[("Coded one", Some("7E0000:FF")), ("Description only", None)],
            ),
            ("Beta Run (USA)", &[("Only a description", None)]),
        ],
    );
    let dest = env.root.join("dest");
    let run = install_json(&env, &m, &dest);
    let entries = run["entries"].as_array().unwrap();
    let alpha = entries
        .iter()
        .find(|e| {
            e["destination_path"]["display"]
                .as_str()
                .is_some_and(|p| p.ends_with("Alpha Quest (USA).cht"))
        })
        .expect("Alpha Quest is installed");
    assert_eq!(alpha["applied"], true);
    let text = fs::read_to_string(alpha["destination_path"]["display"].as_str().unwrap()).unwrap();
    assert!(
        text.starts_with("# EmuWiz") || text.trim_start().starts_with("cheats"),
        "{text:.80}"
    );
    assert!(text.contains("cheats = 1\n"), "{text}");
    assert!(text.contains("7E0000:FF"));
    assert!(!text.contains("Description only"));
    let beta = entries
        .iter()
        .find(|e| {
            e["source_path"]["display"].as_str().is_some()
                && e["reason_code"] == "no_installable_cheats"
        })
        .expect("the description-only game is reported with its reason");
    assert_eq!(beta["applied"], false);
    assert_eq!(beta["outcome"], "skipped_not_eligible");
    assert!(!dest.join("SNES").join("Beta Run (USA).cht").exists());
    assert!(
        fs::read_dir(dest.join("SNES")).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with('.')),
        "no temporary residue"
    );

    // The read-only preview says so in words too.
    let out = env
        .cli()
        .arg("retroarch-cheat-catalogue")
        .arg(&m)
        .arg("--cheat-destination-root")
        .arg(&dest)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("Skipped: no usable cheat codes: 1 game(s)"),
        "{text}"
    );
}

/// Runs the command that adds to `file`. It looks at every process of the
/// computer, so it rightly refuses while another test's stand-in named
/// `retroarch` runs. Such a refusal has to leave the file alone; it is asked
/// again until that stand-in has ended.
fn add_when_no_retroarch_runs(
    env: &Env,
    manifest: &Path,
    dest: &Path,
    file: &Path,
) -> serde_json::Value {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let before = fs::read(file).unwrap();
        let out = env
            .cli()
            .arg("retroarch-cheat-install")
            .arg(manifest)
            .arg("--cheat-destination-root")
            .arg(dest)
            .args(["--yes", "--replace-different", "--json"])
            .output()
            .unwrap();
        let run: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let running = run["added_to_existing"][0]["refused"]
            .as_str()
            .is_some_and(|why| why.contains("RetroArch is running"));
        if !running || std::time::Instant::now() >= until {
            return run;
        }
        assert_eq!(fs::read(file).unwrap(), before, "{run}");
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// `--replace-different` adds to a cheat file that is there and never replaces
/// it; asking twice adds nothing twice.
#[test]
fn cheats_already_in_a_file_are_kept_and_new_ones_added_once() {
    let env = Env::new();
    library(&env, &["Alpha Quest (USA)"]);
    let m = manifest_with_codes(
        &env,
        &[("Alpha Quest (USA)", &[("Coded one", Some("7E0000:FF"))])],
    );
    let dest = env.root.join("dest");
    let file = dest.join("SNES/Alpha Quest (USA).cht");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let own = "cheats = 1\n\ncheat0_desc = \"Mine\"\ncheat0_code = \"7E1234:01\"\n\
               cheat0_enable = true\n";
    fs::write(&file, own).unwrap();
    // Without the option the file is not touched.
    install_json(&env, &m, &dest);
    assert_eq!(fs::read_to_string(&file).unwrap(), own);
    let mut written = Vec::new();
    for added in [1, 0] {
        let run = add_when_no_retroarch_runs(&env, &m, &dest, &file);
        let file_report = &run["added_to_existing"][0];
        assert_eq!(file_report["refused"], serde_json::Value::Null, "{run}");
        assert_eq!(file_report["added"].as_array().unwrap().len(), added);
        let note = run["note"].as_str().unwrap();
        assert!(note.contains("retroarch-cheat-setup with --core"), "{note}");
        written.push(fs::read_to_string(&file).unwrap());
    }
    assert_eq!(written[0], written[1]);
    assert!(written[0].starts_with("cheats = 2\n"), "{}", written[0]);
    assert!(written[0].contains(&own["cheats = 1\n".len()..].trim_end().to_string()));
    assert!(written[0].contains("cheat1_code = \"7E0000:FF\""));
}

/// Review of Part 2: a relative `--cheat-destination-root` previews relative
/// paths while the safety assessment works on absolute ones. The same
/// destination must not be refused as "differs from the preview".
#[test]
fn relative_destination_root_installs_at_the_previewed_path() {
    let env = Env::new();
    library(&env, &["Alpha Quest (USA)"]);
    let m = manifest(&env, &["Alpha Quest (USA)"]);
    let run = install_json(&env, &m, Path::new("dest"));
    let entries = run["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{run}");
    assert_eq!(entries[0]["applied"], true, "{run}");
    assert_eq!(entries[0]["outcome"], "installed_new", "{run}");
    assert!(env.root.join("dest/SNES/Alpha Quest (USA).cht").is_file());
}
