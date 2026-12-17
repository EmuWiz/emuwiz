//! Local acceptance helper, never committed: prepares a real Explore launch of a zipped game and writes the command to a file.
use archivefs_core::patch_manager::parse_known_discoveries;
use archivefs_core::research_launch::{ResearchCheat, ResearchRequest, Runner, prepare, stage_zipped_game};
use std::path::{Path, PathBuf};

#[test]
#[ignore]
fn prepare_real_zip_explore() {
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
    let list = parse_known_discoveries(&std::fs::read(var("ZE_LIST")).unwrap()).unwrap();
    let id = var("ZE_ID");
    let entry = list.search(&var("ZE_QUERY"), 200).into_iter().find(|e| e.id == id).expect("entry");
    let launch = entry.launch.as_ref().expect("launch");
    let zip = PathBuf::from(var("ZE_ZIP"));
    let staged = stage_zipped_game(&entry.system, &zip).expect("stage");
    let cheat = entry.native.as_ref().map(|n| ResearchCheat { description: &entry.title, code: &n.code });
    let home = PathBuf::from(var("ZE_REAL_HOME"));
    let core_path = var("ZE_CORE");
    let scratch = var("ZE_SCRATCH");
    let request = ResearchRequest {
        launch,
        cheat,
        rom: staged.path(),
        core: Path::new(&core_path),
        state: None,
        runner: Runner::Flatpak { program: "/usr/bin/flatpak".into(), user_dir: home.join(".local/share/flatpak") },
        scratch_parent: Path::new(&scratch),
        real_home: Some(&home),
        passthrough_env: vec![],
    };
    let p = prepare(&request).expect("prepare");
    let mut out = format!("scratch={}\nprogram={}\n", p.scratch.display(), p.program.display());
    for a in &p.args { out += &format!("arg={}\n", a.to_string_lossy()); }
    for (k, v) in &p.env { out += &format!("env={}={}\n", k.to_string_lossy(), v.to_string_lossy()); }
    for i in &p.instructions { out += &format!("note={i}\n"); }
    std::fs::write(var("ZE_OUT"), out).unwrap();
    std::mem::forget(staged);
}
