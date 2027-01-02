use super::*;
use std::fs;

const COPY: &str = "0123456789abcdef01234567";

struct Machine(tempfile::TempDir);

impl Machine {
    /// RetroArch with a stand-in for blueMSX and every turbo R file.
    fn new(settings: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let machine = Self(dir);
        machine.write(
            "retroarch.cfg",
            &format!(
                "system_directory = \"{}\"\n{settings}",
                machine.path("system").display()
            ),
        );
        machine.write("bluemsx_libretro.so", "..bluemsx_msxtype..");
        for file in SYSTEM_FILES {
            machine.write(&format!("system/{file}"), "stand-in");
        }
        machine
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn text(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.path(name)).ok()
    }

    fn start(&self) -> Result<(), String> {
        let settings = Settings::at(&self.path("retroarch.cfg"), None)?;
        let started = format!("/data/game-working/{COPY}/F-Nano 2.dsk");
        let core = self.path("bluemsx_libretro.so");
        let arguments = ["-L".into(), core.into_os_string(), started.clone().into()];
        set_up(&settings, Path::new(&started), &arguments)
    }
}

#[test]
fn only_this_games_copy_is_started_as_a_turbo_r() {
    let core = "bluemsx_msxtype = \"Auto\"\nbluemsx_sync = \"60Hz\"\n";
    let machine = Machine::new("");
    machine.write("config/blueMSX/blueMSX.opt", core);
    let before = machine.text("retroarch.cfg");
    machine.start().unwrap();
    let own = format!("config/blueMSX/{COPY}.opt");
    let made = "bluemsx_sync = \"60Hz\"\nbluemsx_msxtype = \"MSXturboR\"\n";
    assert_eq!(machine.text(&own).as_deref(), Some(made));
    assert_eq!(
        machine.text("config/blueMSX/blueMSX.opt").as_deref(),
        Some(core)
    );
    assert_eq!(machine.text("retroarch.cfg"), before);
    // Another turbo R chosen in RetroArch since is kept.
    let since = "bluemsx_msxtype = \"MSXturboR - Panasonic FS-A1GT\"\n";
    machine.write(&own, since);
    machine.start().unwrap();
    assert_eq!(machine.text(&own).as_deref(), Some(since));
}

#[test]
fn fmsx_under_bluemsx_s_name_is_refused() {
    let machine = Machine::new("");
    machine.write("bluemsx_libretro.so", "fMSX fmsx_mode");
    let refusal = machine.start().unwrap_err();
    assert!(
        refusal.contains("another emulator under its name"),
        "{refusal}"
    );
    assert!(!machine.path("config").exists());
}

#[test]
fn each_missing_system_file_is_named_with_its_place() {
    let machine = Machine::new("");
    fs::remove_file(machine.path("system/Machines/Shared Roms/MSXTR.ROM")).unwrap();
    let refusal = machine.start().unwrap_err();
    assert!(
        refusal.contains("Machines/Shared Roms/MSXTR.ROM"),
        "{refusal}"
    );
    assert!(!refusal.contains("MSXTREXT.ROM"), "{refusal}");
    assert!(refusal.contains(machine.path("system").to_str().unwrap()));
    assert!(!machine.path("config").exists());
}

#[test]
fn a_game_that_would_start_as_an_msx2_is_not_started() {
    assert!(
        Machine::new("game_specific_options = \"false\"\n")
            .start()
            .is_err()
    );
    for file in [format!("{COPY}.opt"), "F-Nano 2.opt".to_string()] {
        let machine = Machine::new("");
        let name = format!("config/blueMSX/{file}");
        let text = "bluemsx_msxtype = \"MSX2\"\n";
        machine.write(&name, text);
        let refusal = machine.start().unwrap_err();
        assert!(refusal.contains(&file), "{refusal}");
        assert_eq!(machine.text(&name).as_deref(), Some(text));
    }
}
