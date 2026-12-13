use super::*;

const CHT: &str = "cheats = 3\n\n\
cheat0_desc = \"Lives\"\ncheat0_code = \"\"\ncheat0_enable = true\n\
cheat0_handler = \"1\"\ncheat0_memory_search_size = \"3\"\ncheat0_cheat_type = \"1\"\n\
cheat0_value = \"9\"\ncheat0_address = \"256\"\n\n\
cheat1_desc = \"Money\"\ncheat1_code = \"\"\ncheat1_enable = true\n\
cheat1_handler = \"1\"\ncheat1_memory_search_size = \"3\"\ncheat1_cheat_type = \"1\"\n\
cheat1_value = \"153\"\ncheat1_address = \"4936\"\n\n\
cheat2_desc = \"Balls\"\ncheat2_code = \"\"\ncheat2_enable = true\n\
cheat2_handler = \"1\"\ncheat2_memory_search_size = \"3\"\ncheat2_cheat_type = \"1\"\n\
cheat2_value = \"99\"\ncheat2_address = \"4960\"\n";

#[test]
fn bank_1_entries_are_written_off_and_others_stay_on() {
    let (text, toggles) = switch_off(CHT, &[0x1348, 0x1360]).unwrap();
    assert!(text.contains("cheat0_enable = true"));
    assert!(text.contains("cheat1_enable = false"));
    assert!(text.contains("cheat2_enable = false"));
    assert_eq!(
        toggles,
        vec![
            Toggle {
                index: 1,
                real: 0xD348,
                value: 0x99,
                name: "Money".into()
            },
            Toggle {
                index: 2,
                real: 0xD360,
                value: 99,
                name: "Balls".into()
            },
        ]
    );
}

#[test]
fn a_wire_missing_from_the_file_changes_nothing() {
    assert!(switch_off(CHT, &[0x1348, 0x1400]).is_err());
    assert!(switch_off(CHT, &[0x2348]).is_err(), "outside work RAM");
}

fn files(dir: &Path, global: bool) -> OptionFiles {
    OptionFiles {
        config_dir: dir.join("config"),
        global,
        core_options_path: dir.join("retroarch-core-options.cfg"),
    }
}

#[test]
fn hardware_mode_follows_retroarchs_order_and_never_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let game = d.join("roms").join("Red.gb");
    std::fs::create_dir_all(d.join("config/Gambatte")).unwrap();
    let f = files(d, true);
    assert_eq!(hardware_mode(&f, &game).unwrap(), HardwareMode::Original);

    let core = d.join("retroarch-core-options.cfg");
    std::fs::write(&core, "a = \"1\"\ngambatte_gb_hwmode = \"GBC\"\n").unwrap();
    assert_eq!(
        hardware_mode(&f, &game).unwrap(),
        HardwareMode::ForTheCore {
            value: "GBC".into(),
            file: core.clone()
        }
    );
    // Not global: the core's own .opt is read instead.
    assert_eq!(
        hardware_mode(&files(d, false), &game).unwrap(),
        HardwareMode::Original
    );

    std::fs::write(
        d.join("config/Gambatte/roms.opt"),
        "gambatte_gb_hwmode = \"Auto\"\n",
    )
    .unwrap();
    assert_eq!(hardware_mode(&f, &game).unwrap(), HardwareMode::Original);
    std::fs::write(
        d.join("config/Gambatte/Red.opt"),
        "gambatte_gb_hwmode = \"GBA\"\n",
    )
    .unwrap();
    assert_eq!(
        hardware_mode(&f, &game).unwrap(),
        HardwareMode::ForThisGame("GBA".into())
    );
    assert_eq!(
        std::fs::read_to_string(&core).unwrap(),
        "a = \"1\"\ngambatte_gb_hwmode = \"GBC\"\n"
    );
}

#[test]
fn the_options_copy_keeps_every_option_and_sets_only_gb() {
    let copy = options_copy_text("a = \"1\"\ngambatte_gb_hwmode = \"GBC\"\nb = \"2\"\n");
    assert_eq!(copy, "a = \"1\"\nb = \"2\"\ngambatte_gb_hwmode = \"GB\"\n");
}

#[test]
fn option_files_follow_the_persons_settings() {
    let real = Path::new("/h/.config/retroarch/retroarch.cfg");
    let f = option_files("", real, None).unwrap();
    assert_eq!(f.config_dir, Path::new("/h/.config/retroarch/config"));
    assert!(!f.global);
    let f = option_files(
        "global_core_options = \"true\"\ncore_options_path = \"~/o.cfg\"\nrgui_config_directory = \"/c\"\n",
        real,
        Some(Path::new("/h")),
    )
    .unwrap();
    assert_eq!(f.core_options_path, Path::new("/h/o.cfg"));
    assert_eq!(f.config_dir, Path::new("/c"));
    assert!(f.global);
    assert!(option_files("core_options_path = \"rel.cfg\"\n", real, None).is_none());
}

/// RetroArch as measured: two 4 KiB work RAM descriptors, cheats held once
/// toggled on.
struct Fake {
    crc: u32,
    wram: Vec<u8>,
    descriptors: Vec<(u32, u32)>,
    cheats: Vec<(u32, u8, bool)>,
    index: usize,
    sent: Vec<String>,
    replies: std::collections::VecDeque<String>,
    contentless: usize,
    dead_after_toggle: bool,
    /// RetroArch's log of switches.
    log: std::collections::VecDeque<(u32, String)>,
    /// Commands since the last `GET_STATUS` round trips: RetroArch takes one
    /// cheat command per frame (measured).
    trips: usize,
}

impl Fake {
    fn new() -> Self {
        Fake {
            crc: 0x1234,
            wram: vec![0; 0x2000],
            descriptors: vec![(0xC000, 0x1000), (0xD000, 0x1000)],
            cheats: vec![
                (0xC100, 9, true),
                (0xD348, 0x99, false),
                (0xD360, 99, false),
            ],
            index: 0,
            sent: Vec::new(),
            replies: Default::default(),
            contentless: 0,
            dead_after_toggle: false,
            log: Default::default(),
            trips: 2,
        }
    }
}

impl Link for Fake {
    fn send(&mut self, command: &str) -> Result<(), String> {
        if self.dead_after_toggle && self.sent.iter().any(|c| c == "CHEAT_TOGGLE") {
            return Err("RetroArch stopped taking commands".into());
        }
        self.sent.push(command.to_string());
        for (a, v, on) in &self.cheats {
            if *on {
                self.wram[(*a - 0xC000) as usize] = *v;
            }
        }
        let mut words = command.split(' ');
        let word = words.next().unwrap();
        if word.starts_with("CHEAT_") {
            if std::mem::take(&mut self.trips) < 2 {
                return Ok(()); // lost: too soon after the last one
            }
        } else if word == "GET_STATUS" {
            self.trips += 1;
        }
        match word {
            "GET_STATUS" if self.contentless > 0 => {
                self.contentless -= 1;
                self.replies.push_back(CONTENTLESS.into());
            }
            "GET_STATUS" => self.replies.push_back(format!(
                "GET_STATUS PLAYING game_boy,Red,crc32={:x}",
                self.crc
            )),
            "READ_CORE_MEMORY" => {
                let at = u32::from_str_radix(words.next().unwrap(), 16).unwrap();
                let len: u32 = words.next().unwrap().parse().unwrap();
                let reply = match self
                    .descriptors
                    .iter()
                    .find(|(s, n)| at >= *s && at < s + n)
                {
                    None => format!("READ_CORE_MEMORY {at:x} -1 no memory descriptor"),
                    Some((s, n)) => {
                        let len = len.min(s + n - at);
                        let mut r = format!("READ_CORE_MEMORY {at:x}");
                        for i in 0..len {
                            let b = self.wram[(at + i - 0xC000) as usize];
                            r.push_str(&format!(" {b:02X}"));
                        }
                        r
                    }
                };
                self.replies.push_back(reply);
            }
            "CHEAT_INDEX_PLUS" => self.index += 1,
            "CHEAT_INDEX_MINUS" => self.index -= 1,
            "CHEAT_TOGGLE" => self.cheats[self.index].2 ^= true,
            other => return Err(format!("unexpected command {other}")),
        }
        if word.starts_with("CHEAT_") {
            let on = if self.cheats[self.index].2 {
                "on"
            } else {
                "off"
            };
            self.log.push_back((self.index as u32, on.into()));
        }
        Ok(())
    }

    fn line(&mut self, _: Instant) -> Result<Option<String>, String> {
        Ok(self.replies.pop_front())
    }

    fn switched(&mut self, _: Instant) -> Result<Option<(u32, String)>, String> {
        Ok(self.log.pop_front())
    }
}

fn toggles() -> Vec<Toggle> {
    switch_off(CHT, &[0x1348, 0x1360]).unwrap().1
}

#[test]
fn the_cheats_are_turned_on_only_after_the_map_check_and_read_back() {
    let mut fake = Fake::new();
    fake.contentless = 2;
    run(&mut fake, &mut Switches::default(), 0x1234, &toggles()).unwrap();
    assert_eq!(fake.wram[0x1348], 0x99);
    assert_eq!(fake.wram[0x1360], 99);
    let first_toggle = fake
        .sent
        .iter()
        .position(|c| c.starts_with("CHEAT_"))
        .unwrap();
    let probes: Vec<_> = fake.sent[..first_toggle]
        .iter()
        .filter(|c| c.starts_with("READ_CORE_MEMORY"))
        .collect();
    assert_eq!(
        probes,
        [
            "READ_CORE_MEMORY c000 4097",
            "READ_CORE_MEMORY d000 4097",
            "READ_CORE_MEMORY e000 1"
        ]
    );
    // Only these commands ever go to RetroArch (CHRONOS).
    assert!(fake.sent.iter().all(|c| {
        [
            "GET_STATUS",
            "READ_CORE_MEMORY",
            "CHEAT_INDEX_PLUS",
            "CHEAT_INDEX_MINUS",
            "CHEAT_TOGGLE",
        ]
        .contains(&c.split(' ').next().unwrap())
    }));
}

fn refused(mut fake: Fake, crc: u32) -> String {
    let Failure::Off(why) = run(&mut fake, &mut Switches::default(), crc, &toggles()).unwrap_err()
    else {
        panic!("nothing was turned on, so nothing may be on");
    };
    assert!(
        !fake.sent.iter().any(|c| c.starts_with("CHEAT_")),
        "nothing is turned on: {why}"
    );
    assert_eq!(fake.wram[0x1348], 0);
    why
}

#[test]
fn another_game_or_map_turns_nothing_on() {
    assert!(refused(Fake::new(), 0x9999).contains("not the file"));
    let mut one_block = Fake::new();
    one_block.descriptors = vec![(0xC000, 0x2000)];
    assert!(refused(one_block, 0x1234).contains("memory map"));
    let mut echo = Fake::new();
    echo.descriptors.push((0xE000, 0x1000));
    echo.wram.resize(0x3000, 0);
    assert!(refused(echo, 0x1234).contains("memory map"));
}

#[test]
fn a_toggle_that_does_not_read_back_is_reported() {
    let mut fake = Fake::new();
    fake.cheats[1].1 = 0x11; // RetroArch holds something else
    let Failure::Off(why) =
        run(&mut fake, &mut Switches::default(), 0x1234, &toggles()).unwrap_err()
    else {
        panic!("it was turned back off");
    };
    assert!(why.contains("Money"), "{why}");
    assert!(fake.cheats.iter().skip(1).all(|c| !c.2), "turned back off");
}

/// Codex (#734): a failure part-way never leaves earlier entries running
/// while the person is told the cheats are off.
#[test]
fn a_later_failure_turns_the_earlier_cheats_back_off() {
    let mut fake = Fake::new();
    fake.cheats[2].1 = 0x11; // the second bank-1 entry never reads back
    let Failure::Off(why) =
        run(&mut fake, &mut Switches::default(), 0x1234, &toggles()).unwrap_err()
    else {
        panic!("both were turned back off");
    };
    assert!(why.contains("Balls"), "{why}");
    assert!(!fake.cheats[1].2 && !fake.cheats[2].2, "{:?}", fake.cheats);
    assert!(fake.cheats[0].2, "the bank-0 cheat is untouched");
}

#[test]
fn a_connection_lost_after_a_toggle_says_the_cheats_may_be_on() {
    let mut fake = Fake::new();
    fake.dead_after_toggle = true;
    let Failure::MaybeOn(why) =
        run(&mut fake, &mut Switches::default(), 0x1234, &toggles()).unwrap_err()
    else {
        panic!("its state is unknown, so it may be on");
    };
    assert!(why.contains("stopped"), "{why}");
}
