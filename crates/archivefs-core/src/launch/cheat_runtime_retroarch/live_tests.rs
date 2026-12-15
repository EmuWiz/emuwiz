use super::*;
use std::collections::VecDeque;

/// RetroArch with a Mega Drive game, as measured: one cheat command per
/// frame (two status round trips), none while its menu is open, values held
/// only while the game runs, and a log line for every switch it made.
struct Fake {
    ram: Vec<u8>,
    /// (offset, value, on)
    cheats: Vec<(usize, u8, bool)>,
    index: usize,
    trips: usize,
    paused: bool,
    menu: bool,
    game: &'static str,
    words: [&'static str; 2],
    /// The game sets this offset back itself on every frame.
    fights: Option<usize>,
    replies: VecDeque<String>,
    log: VecDeque<(u32, String)>,
    toggles: usize,
}

impl Fake {
    fn frame(&mut self) {
        if self.paused {
            return;
        }
        for (at, value, on) in &self.cheats {
            if *on && self.fights != Some(*at) {
                self.ram[*at] = *value;
            }
        }
    }
}

impl Link for Fake {
    fn send(&mut self, command: &str) -> Result<(), String> {
        self.frame();
        let words: Vec<&str> = command.split(' ').collect();
        match words[0] {
            "GET_STATUS" => {
                self.trips += 1;
                self.replies.push_back(format!(
                    "GET_STATUS {} mega_drive,{},crc32=1234",
                    if self.paused { "PAUSED" } else { "PLAYING" },
                    self.game
                ));
            }
            "READ_CORE_RAM" => {
                let at = usize::from_str_radix(words[1], 16).unwrap();
                assert_eq!(words[2], "1");
                self.replies
                    .push_back(format!("READ_CORE_RAM {at:x} {:02X}", self.ram[at]));
            }
            "CHEAT_INDEX_PLUS" | "CHEAT_INDEX_MINUS" | "CHEAT_TOGGLE" => {
                if std::mem::take(&mut self.trips) < 2 || self.menu {
                    return Ok(());
                }
                match words[0] {
                    "CHEAT_INDEX_PLUS" => self.index += 1,
                    "CHEAT_INDEX_MINUS" => self.index -= 1,
                    _ => {
                        self.toggles += 1;
                        self.cheats[self.index].2 ^= true;
                    }
                }
                let word = self.words[usize::from(self.cheats[self.index].2)];
                self.log.push_back((self.index as u32, word.into()));
            }
            other => return Err(format!("unexpected command {other}")),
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

const PROFILE: &str = "mega-drive-genesis-plus-gx";

/// Lives (held from the start), Rings (two bytes), Clock (once), and a
/// second value for Lives.
fn session() -> (Fake, Worker) {
    let one = |address: u32, value: u32| ChtWrite {
        address,
        size: 3,
        big_endian: false,
        value,
    };
    let cheat = |name: &str, once, start_on, at: &[(u32, u8)]| LiveCheat {
        id: name.into(),
        name: name.into(),
        once,
        start_on,
        profile: PROFILE.into(),
        writes: at
            .iter()
            .map(|(a, v)| one((a & 0xffff) ^ 1, u32::from(*v)))
            .collect(),
        bytes: at.to_vec(),
    };
    let specs = vec![
        cheat("Lives", false, true, &[(0xff0010, 9)]),
        cheat("Rings", false, false, &[(0xff0020, 1), (0xff0021, 2)]),
        cheat("Clock", true, false, &[(0xff0030, 7)]),
        cheat("Five lives", false, false, &[(0xff0010, 5)]),
    ];
    let fake = Fake {
        ram: vec![3; 0x100],
        cheats: vec![
            (0x11, 9, true),
            (0x21, 1, false),
            (0x20, 2, false),
            (0x31, 7, false),
            (0x11, 5, false),
        ],
        index: 0,
        trips: 2,
        paused: false,
        menu: false,
        game: "Sonic",
        words: ["off", "on"],
        fights: None,
        replies: VecDeque::new(),
        log: VecDeque::new(),
        toggles: 0,
    };
    let places = vec![vec![0], vec![1, 2], vec![3], vec![4]];
    let worker = Worker::new(specs, places, Switches::default(), &[], None);
    (fake, worker)
}

fn ask_for(fake: &mut Fake, worker: &mut Worker, request: LiveRequest) {
    worker.handle(fake, request).unwrap();
    for _ in 0..5 {
        worker.tick(fake).unwrap();
    }
}

#[test]
fn a_cheat_is_switched_on_and_off_while_the_game_runs() {
    let (mut fake, mut worker) = session();
    assert!(worker.states()[0].on && !worker.states()[1].on);
    ask_for(&mut fake, &mut worker, LiveRequest::On(1));
    assert!(worker.states()[1].on);
    assert_eq!((fake.ram[0x21], fake.ram[0x20]), (1, 2));
    ask_for(&mut fake, &mut worker, LiveRequest::Off(1));
    ask_for(&mut fake, &mut worker, LiveRequest::Off(0));
    assert!(worker.states().iter().all(|s| !s.on && s.problem.is_none()));
    assert!(fake.cheats.iter().all(|c| !c.2));
    fake.ram[0x11] = 3;
    fake.frame();
    assert_eq!(fake.ram[0x11], 3, "the game has its own value back");
}

#[test]
fn a_one_time_cheat_writes_its_value_and_lets_go() {
    let (mut fake, mut worker) = session();
    ask_for(&mut fake, &mut worker, LiveRequest::Once(2));
    let clock = worker.states()[2].clone();
    assert_eq!((clock.on, clock.changing, clock.used), (false, false, 1));
    assert_eq!(fake.ram[0x31], 7);
    assert!(!fake.cheats[3].2);
    fake.ram[0x31] = 6; // the game counts on
    ask_for(&mut fake, &mut worker, LiveRequest::Once(2));
    assert_eq!((worker.states()[2].used, fake.ram[0x31]), (2, 7));
}

#[test]
fn a_paused_game_shows_changing_until_it_goes_on() {
    let (mut fake, mut worker) = session();
    worker.show(2, |s| s.changing = true);
    fake.paused = true;
    ask_for(&mut fake, &mut worker, LiveRequest::Once(2));
    assert!(worker.states()[2].changing && worker.states()[2].used == 0);
    fake.paused = false;
    for _ in 0..5 {
        worker.tick(&mut fake).unwrap();
    }
    assert_eq!((worker.states()[2].used, fake.ram[0x31]), (1, 7));
}

/// Measured: RetroArch drops cheat commands while its menu is open.
#[test]
fn an_open_menu_never_makes_the_page_wrong() {
    let (mut fake, mut worker) = session();
    fake.menu = true;
    ask_for(&mut fake, &mut worker, LiveRequest::Off(0));
    let lives = worker.states()[0].clone();
    assert!(lives.on && fake.cheats[0].2, "still held, and shown so");
    assert_eq!(lives.problem.as_deref(), Some(NOT_TAKEN));
    ask_for(&mut fake, &mut worker, LiveRequest::On(1));
    assert!(!worker.states()[1].on);
    fake.menu = false;
    ask_for(&mut fake, &mut worker, LiveRequest::Off(0));
    assert!(!worker.states()[0].on && !fake.cheats[0].2);
}

#[test]
fn a_value_the_game_never_holds_is_switched_off_again() {
    let (mut fake, mut worker) = session();
    fake.fights = Some(0x21);
    worker.handle(&mut fake, LiveRequest::On(1)).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while worker.waiting.is_some() && Instant::now() < end {
        worker.tick(&mut fake).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(worker.states()[1].problem.as_deref(), Some(NOT_HELD));
    assert!(!worker.states()[1].on && !fake.cheats[1].2 && !fake.cheats[2].2);
}

#[test]
fn two_values_for_one_place_are_never_held_together() {
    let (mut fake, mut worker) = session();
    ask_for(&mut fake, &mut worker, LiveRequest::On(3));
    let five = worker.states()[3].clone();
    assert!(!five.on && five.problem.unwrap().contains("Lives"));
    assert_eq!(fake.toggles, 0);
}

#[test]
fn another_game_is_never_switched() {
    let (mut fake, mut worker) = session();
    assert_eq!(worker.same_game(&mut fake).unwrap(), Some(false));
    fake.game = "Other";
    ask_for(&mut fake, &mut worker, LiveRequest::On(1));
    assert_eq!(worker.states()[1].problem.as_deref(), Some(OTHER_GAME));
    assert_eq!(fake.toggles, 0);
}

/// RetroArch's words are translated; they are learned, and an entry that
/// was switched in RetroArch's own menu is put right.
#[test]
fn other_languages_and_menu_changes_are_followed() {
    let (mut fake, mut worker) = session();
    fake.words = ["aus", "an"];
    ask_for(&mut fake, &mut worker, LiveRequest::Off(0));
    ask_for(&mut fake, &mut worker, LiveRequest::On(0));
    assert!(worker.states()[0].on && fake.cheats[0].2);
    fake.cheats[0].2 = false; // in RetroArch's menu
    ask_for(&mut fake, &mut worker, LiveRequest::Off(0));
    assert!(!worker.states()[0].on && !fake.cheats[0].2);
}

#[test]
fn the_launch_file_starts_only_the_chosen_cheats_and_knows_every_entry() {
    let (_, worker) = session();
    let specs: Vec<LiveCheat> = worker.cheats.iter().map(|c| c.spec.clone()).collect();
    let mut text = String::from("cheats = 5\n\n");
    let all: Vec<ChtWrite> = specs.iter().flat_map(|c| c.writes.clone()).collect();
    for (i, w) in all.iter().enumerate() {
        text.push_str(&format!(
            "cheat{i}_desc = \"c\"\ncheat{i}_enable = \"true\"\ncheat{i}_handler = \"1\"\n\
             cheat{i}_address = \"{}\"\ncheat{i}_value = \"{}\"\n\
             cheat{i}_memory_search_size = \"3\"\ncheat{i}_big_endian = \"false\"\n\n",
            w.address, w.value
        ));
    }
    let (out, places) = arrange(&text, &specs, &[]).unwrap();
    assert_eq!(places, [vec![0], vec![1, 2], vec![3], vec![4]]);
    assert_eq!(out.matches("_enable = \"true\"").count(), 1);
    assert!(out.contains("cheat0_enable = \"true\""));
    // Waiting for the Game Boy memory-map check: written off.
    let (out, _) = arrange(&text, &specs, &[0]).unwrap();
    assert!(!out.contains("_enable = \"true\""));
    // An entry that belongs to no cheat could start on unseen.
    assert!(arrange(&text, &specs[..3], &[]).is_err());
}

#[test]
fn retroarchs_switch_lines_are_read_in_any_language() {
    assert_eq!(
        parse_switch("[INFO] Cheat: #12 [on]: Lives [x]"),
        Some((12, "on".into()))
    );
    assert_eq!(
        parse_switch("[INFO] Cheat: #0 [aus]: c"),
        Some((0, "aus".into()))
    );
    assert_eq!(parse_switch("[INFO] Applying cheat changes."), None);
    assert_eq!(parse_switch("[INFO] Port: #x [y]"), None);
}

#[test]
fn the_launch_settings_open_the_connection_and_clear_the_cheat_hotkeys() {
    let out = settings("a = \"1\"\nlog_verbosity = \"false\"\n");
    assert!(out.starts_with("a = \"1\"\n"));
    assert_eq!(out.matches("log_verbosity").count(), 1);
    for line in [
        "stdin_cmd_enable = \"true\"",
        "log_verbosity = \"true\"",
        "input_cheat_toggle = \"nul\"",
        "input_cheat_index_plus_btn = \"nul\"",
    ] {
        assert!(out.lines().any(|l| l == line), "{line}");
    }
}

#[test]
fn a_run_counts_as_one_with_cheats_only_once_one_is_asked_for() {
    let controls = |used| {
        let (requests, incoming) = mpsc::channel();
        let shared = Shared {
            cheats: vec![LiveState::default()],
            ended: false,
        };
        let controls = LiveControls {
            shared: Arc::new(Mutex::new(shared)),
            requests,
            used: CheatsUsed::new(used),
            hardcore: true,
        };
        (controls, incoming)
    };
    let (ready, _keep) = controls(false);
    assert!(!ready.used());
    assert!(ready.ends_hardcore());
    ready.request(LiveRequest::On(0));
    assert!(ready.used());
    let (once, _keep) = controls(false);
    once.request(LiveRequest::Once(0));
    assert!(once.used());
    // On from the start: switching it off does not undo that.
    let (on, _keep) = controls(true);
    on.request(LiveRequest::Off(0));
    assert!(on.used());
}
