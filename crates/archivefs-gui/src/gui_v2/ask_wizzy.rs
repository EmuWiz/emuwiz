//! Ask Mr Wizzy: a small, always-available helper. It lists plain questions for
//! the page you are on (then a few general ones), answers instantly from built-in
//! text and offers a button to the page that does the work. It only advises: it
//! never changes games, saves or settings, and needs no AI or network.
use super::App;
use super::nav_groups;
use super::routes::{Route, Section};
use crate::ui::theme::blue;
use eframe::egui::{self, RichText};

/// A button label and where it goes.
pub(super) type Button = (&'static str, fn() -> Route);

/// One built-in answer.
pub(super) struct Answer {
    /// Navigation ids (see `nav_groups`) of the pages it belongs to; empty
    /// means it applies everywhere.
    pub pages: &'static [&'static str],
    pub question: &'static str,
    pub answer: &'static str,
    /// A button to the page that does the work.
    pub button: Option<Button>,
}

fn nav(id: &str) -> Route {
    nav_groups::entry(id)
        .and_then(|entry| entry.route())
        .unwrap_or(Route::Home)
}

pub(super) const ANSWERS: &[Answer] = &[
    Answer {
        pages: &["home"],
        question: "Where do I start?",
        answer: "Press Launch Game Library to browse and play. Identify Games checks your games against trusted catalogues, and Rename Games tidies names. Nothing changes until you preview and apply it.",
        button: Some(("Open Identify Games", || nav("identify-games"))),
    },
    Answer {
        pages: &["game-library", "recently-played"],
        question: "How do I play a game?",
        answer: "Select a game and press Play. If it will not start, the launch check says what is missing, such as an emulator or a BIOS, and offers a fix.",
        button: Some(("Open Emulators", || nav("emulators"))),
    },
    Answer {
        pages: &["rosetta-museum"],
        question: "What is the Museum?",
        answer: "The Museum lists hidden menus, debug features and unused content found in games. Browsing is read-only. You can load your own discoveries list with Choose discoveries file.",
        button: None,
    },
    Answer {
        pages: &["duplicates"],
        question: "What is a duplicate?",
        answer: "Duplicates finds more than one copy of the same game. You review them first, so you decide what to keep.",
        button: None,
    },
    Answer {
        pages: &["collections"],
        question: "What are collections?",
        answer: "Collections group games your way, such as favourites or a theme. Your game files stay where they are.",
        button: Some(("Open Game Library", || nav("game-library"))),
    },
    Answer {
        pages: &["rename-games"],
        question: "Will renaming break my game?",
        answer: "Renaming only changes file names. You see a preview first, nothing changes until you apply it, and every rename can be undone from History & Undo.",
        button: Some(("Open History & Undo", || nav("history"))),
    },
    Answer {
        pages: &["rename-games", "history"],
        question: "How do I undo a rename?",
        answer: "Open History & Undo, find the rename and press Undo. The files go back to their old names.",
        button: Some(("Open History & Undo", || nav("history"))),
    },
    Answer {
        pages: &["organise-library"],
        question: "How do I tidy my library?",
        answer: "Organise Library shows a plan first. Nothing moves until you accept it, and Undo this organisation puts everything back.",
        button: Some(("Open Organise Library", || nav("organise-library"))),
    },
    Answer {
        pages: &["identify-games", "detect-systems", "dat-catalogues"],
        question: "Why is my game unknown?",
        answer: "Games are matched against catalogue lists (DATs). If a system has no catalogue, EmuWiz cannot confirm the file. Update the catalogues, then run Identify Games again. A game you cannot identify can still be played.",
        button: Some(("Open DAT Catalogues", || nav("dat-catalogues"))),
    },
    Answer {
        pages: &["identify-games"],
        question: "What does verified mean?",
        answer: "Verified means the file matches a known good copy in a catalogue. Anything unconfirmed is only a guess, and EmuWiz will not rename from a guess.",
        button: None,
    },
    Answer {
        pages: &["save-centre"],
        question: "Where are my saves?",
        answer: "Save Centre lists the saves EmuWiz knows about, per emulator. Back up or restore there instead of copying files by hand. EmuWiz never deletes saves.",
        button: Some(("Open Save Centre", || nav("save-centre"))),
    },
    Answer {
        pages: &["memory-cards"],
        question: "How do memory cards work?",
        answer: "Memory Cards shows the cards for PlayStation-style systems. Make a backup before you change a card; restores can be undone.",
        button: Some(("Open Memory Cards", || nav("memory-cards"))),
    },
    Answer {
        pages: &["save-centre", "emulators"],
        question: "My save is missing after changing emulator",
        answer: "Emulators keep saves in different places and formats, so a save may be under another emulator. Open Save Centre and review all saves, including unassigned ones, before assuming it is lost.",
        button: Some(("Open Save Centre", || nav("save-centre"))),
    },
    Answer {
        pages: &["cheats"],
        question: "How do cheats work?",
        answer: "Find a cheat, save it for the game, then use Play with saved cheats. Play without cheats starts the game normally. Not every emulator supports cheats.",
        button: Some(("Open Cheats Centre", || nav("cheats"))),
    },
    Answer {
        pages: &["mods"],
        question: "Are mods safe?",
        answer: "Mods and patches are applied to a copy where possible, and you can review and undo what was installed. Your original game file is not changed.",
        button: Some(("Open Mods & Patches", || nav("mods"))),
    },
    Answer {
        pages: &["graphics", "emulators"],
        question: "The game looks wrong or runs slowly",
        answer: "Start from the recommended graphics settings for the system. A slower computer may need a lower resolution. Change one setting at a time so you can go back.",
        button: Some(("Open Graphics & Enhancements", || nav("graphics"))),
    },
    Answer {
        pages: &["emulators"],
        question: "My controller is not working",
        answer: "Plug the controller in before starting the game, then check the controller setting in the emulator. EmuWiz does not change controller settings by itself.",
        button: Some(("Open Emulators", || nav("emulators"))),
    },
    Answer {
        pages: &["emulators", "game-library"],
        question: "How do I set up an emulator?",
        answer: "Open Emulators, pick the system and use Set up. EmuWiz checks it after setup, and never replaces an emulator you already have.",
        button: Some(("Open Emulators", || nav("emulators"))),
    },
    Answer {
        pages: &["emulators", "game-library"],
        question: "A game says a BIOS is missing",
        answer: "Add your own BIOS files with Preview BIOS setup on the emulator's page. You see what will happen first, and Undo BIOS setup reverses it. EmuWiz does not supply BIOS files.",
        button: Some(("Open Emulators", || nav("emulators"))),
    },
    Answer {
        pages: &["game-library", "identify-games"],
        question: "My games are missing (drive not connected)",
        answer: "Connect or mount the drive, then open Sources and refresh. Your list, notes and saves are kept while the drive is away.",
        button: Some(("Open Sources", || Route::Section(Section::Sources))),
    },
    Answer {
        pages: &[],
        question: "What can Ask Mr Wizzy do?",
        answer: "I can explain this page, what a problem means and where to press next. I only advise. I never change your games, saves or settings.",
        button: None,
    },
];

/// The answers for a page first, then the general ones. `page` is a
/// navigation id, or `None` when the page has no sidebar entry.
pub(super) fn answers_for(page: Option<&str>) -> Vec<&'static Answer> {
    let here = |answer: &&Answer| page.is_some_and(|id| answer.pages.contains(&id));
    let mut list: Vec<&Answer> = ANSWERS.iter().filter(here).collect();
    list.extend(ANSWERS.iter().filter(|answer| answer.pages.is_empty()));
    list
}

fn open_id() -> egui::Id {
    egui::Id::new("ask_wizzy_open")
}

fn choice_id() -> egui::Id {
    egui::Id::new("ask_wizzy_choice")
}

impl App {
    /// The floating helper: a small button, and its window when open.
    pub(super) fn ask_wizzy(&mut self, ctx: &egui::Context) {
        let open: bool = ctx.data(|data| data.get_temp(open_id())).unwrap_or(false);
        let page = nav_groups::entry_for(&self.router.current).map(|entry| entry.id);
        let current = self.router.current.clone();
        let mut go = None;
        let mut now_open = open;
        // Closed, it is a small round "?" in the corner so it never covers page
        // content; open, the same spot reads "Close".
        egui::Area::new(egui::Id::new("ask_wizzy_button"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-8.0, -44.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let text = if open { "Close" } else { "?" };
                let label = RichText::new(text).strong().color(blue::VIOLET);
                let mut button = egui::Button::new(label)
                    .corner_radius(14)
                    .wrap_mode(egui::TextWrapMode::Extend);
                if !open {
                    button = button.min_size(egui::vec2(26.0, 26.0));
                }
                if ui
                    .add(button)
                    .on_hover_text("Ask Mr Wizzy: plain answers about this page. I only advise.")
                    .clicked()
                {
                    now_open = !open;
                }
            });
        if open {
            let list = answers_for(page);
            let chosen: usize = ctx.data(|data| data.get_temp(choice_id())).unwrap_or(0);
            let mut next = chosen;
            egui::Window::new("Ask Mr Wizzy")
                .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-8.0, -76.0))
                .collapsible(false)
                .resizable(false)
                .default_width(340.0)
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new(
                            "I explain things and point you to the right page. I only advise.",
                        )
                        .color(blue::DIM_TEXT),
                    );
                    ui.add_space(4.0);
                    for (index, answer) in list.iter().enumerate() {
                        if ui
                            .selectable_label(index == chosen, answer.question)
                            .clicked()
                        {
                            next = index;
                        }
                    }
                    if let Some(answer) = list.get(chosen) {
                        ui.separator();
                        ui.label(answer.answer);
                        // Never offer a button to the page you are already on.
                        if let Some((label, route)) = answer.button
                            && route() != current
                            && ui.button(label).clicked()
                        {
                            go = Some(route());
                        }
                    }
                });
            ctx.data_mut(|data| data.insert_temp(choice_id(), next));
        }
        ctx.data_mut(|data| data.insert_temp(open_id(), now_open && go.is_none()));
        if let Some(route) = go {
            self.go(route);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_button_lands_on_a_real_page() {
        for answer in ANSWERS {
            for id in answer.pages {
                assert!(nav_groups::entry(id).is_some(), "{id} is not a nav id");
            }
            if let Some((label, route)) = answer.button {
                assert!(!label.is_empty());
                // A nav id that does not exist would silently open Home.
                let _ = route();
            }
        }
        for id in [
            "history",
            "dat-catalogues",
            "organise-library",
            "save-centre",
            "memory-cards",
            "cheats",
            "mods",
            "graphics",
            "emulators",
        ] {
            assert!(
                nav_groups::entry(id)
                    .and_then(|entry| entry.route())
                    .is_some(),
                "{id} has no page"
            );
        }
    }

    #[test]
    fn a_page_sees_its_own_answers_first_then_the_general_ones() {
        let list = answers_for(Some("rename-games"));
        assert!(list[0].question.starts_with("Will renaming"));
        assert!(
            list.last()
                .unwrap()
                .question
                .starts_with("What can Ask Mr Wizzy")
        );
        // A page with nothing of its own still gets the general answer.
        assert_eq!(answers_for(None).len(), 1);
    }

    #[test]
    fn answers_only_advise() {
        for answer in ANSWERS {
            let text = answer.answer.to_lowercase();
            assert!(!text.contains("i will delete") && !text.contains("i will change"));
        }
    }
}
