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
        let other = [self.path("none"), self.path("other")];
        set_up(&settings, Path::new(&started), &arguments, &other)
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

/// The real core in one RetroArch and the turbo R's files in another: they are
/// used where they are, for this game only.
#[test]
fn system_files_of_another_retroarch_are_used_where_they_are() {
    let machine = Machine::new("");
    fs::rename(machine.path("system"), machine.path("other")).unwrap();
    fs::create_dir(machine.path("system")).unwrap();
    let before = machine.text("retroarch.cfg");
    let named = format!("config/blueMSX/{COPY}.cfg");
    let made = format!(
        "system_directory = \"{}\"\n",
        machine.path("other").display()
    );
    for _ in 0..2 {
        machine.start().unwrap();
        assert_eq!(machine.text(&named).as_deref(), Some(made.as_str()));
    }
    assert_eq!(machine.text("retroarch.cfg"), before);
    assert_eq!(fs::read_dir(machine.path("system")).unwrap().count(), 0);

    // They went away since: said, and the settings file is named.
    fs::rename(machine.path("other"), machine.path("gone")).unwrap();
    let refusal = machine.start().unwrap_err();
    assert!(refusal.contains(&named), "{refusal}");
}

#[test]
fn a_settings_file_of_the_persons_own_is_left_and_the_files_place_is_said() {
    let own = "video_smooth = \"true\"\n";
    for settings in ["", "auto_overrides_enable = \"false\"\n"] {
        let machine = Machine::new(settings);
        fs::rename(machine.path("system"), machine.path("other")).unwrap();
        let named = format!("config/blueMSX/{COPY}.cfg");
        if settings.is_empty() {
            machine.write(&named, own);
        }
        let refusal = machine.start().unwrap_err();
        assert!(refusal.contains("They are all in"), "{refusal}");
        assert!(refusal.contains(machine.path("other").to_str().unwrap()));
        assert_eq!(
            machine.text(&named).as_deref(),
            settings.is_empty().then_some(own)
        );
    }
}
