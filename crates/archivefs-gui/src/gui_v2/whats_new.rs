//! What's New: the features added since the build the person last installed,
//! as large cards that each open the feature directly.
//!
//! The list is content only: every card points at an existing route, so a
//! card can never reach anything the sidebar could not. Add a card here when
//! a feature a player can see is merged; drop the oldest when it is no longer
//! new.

use eframe::egui::{self, RichText};

use super::nav_groups::{NavIcon, paint_icon};
use super::routes::{Route, Section, ToolPage};
use crate::ui::page_kit;

/// One new feature: what it is in a plain sentence, and where it opens.
pub(super) struct Card {
    pub title: &'static str,
    pub icon: NavIcon,
    pub line: &'static str,
    pub button: &'static str,
    pub route: Route,
    /// A known limit, shown under the card in plain words. Empty when there is none worth saying.
    pub limit: &'static str,
}

/// One entry in front: the card, and where to find the feature.
pub(super) struct Entry {
    pub card: Card,
    /// The page and button to look for, in the words on the screen.
    pub find: &'static str,
    /// A screenshot of the feature working in the window (PNG bytes), when there is one.
    pub picture: Option<&'static [u8]>,
}

/// How Home and the page name this build: the same words in both places.
pub(super) const HEADING: &str = "New in dev.10.8";

/// What dev.10.8 changed for a person, one plain line each. Add a line only for something seen
/// working in the window; a line for work that was only built and tested says so, as the older
/// builds' lines do.
pub(super) fn dev108_lines() -> &'static [&'static str] {
    &[
        "Renaming a large list, such as ZX Spectrum, previews, renames and undoes without the window stalling, and the check before a rename takes about a second instead of over a minute.",
        "Provider keys can be saved and are kept after a restart, also when your home folder holds a leftover Git folder.",
        "Sources & Providers has its own entry in the sidebar.",
        "New games placed in a watched folder are listed by themselves when List new games by themselves is on. It is off by default.",
        "CD32 games are counted under CD32 from the first look.",
        "A busy drive now reads not answering, never not connected.",
        "A package that is not installed has no Play button, and PSP packages are listed as PSP.",
        "Amiga IPF disks start with the plugin installed from the window. The A500+ model set is needed.",
        "The window title, About and the command-line version now name the exact revision and its commit, for example dev.10.8-r10. This is built and tested, but was not yet seen in a window.",
        "Identify my games on Organise Library now appears in Activity while it runs. This is built and tested, but was not yet seen in a window.",
    ]
}

/// What is new in dev.10.7, at most eight, with the problems reported in
/// dev.10.6 first. Add an entry only when the feature is merged and was seen
/// working in the window. An entry whose comment calls it conditional waits
/// for what that comment names: before the release either the comment goes
/// (the entry stays) or the entry does.
pub(super) fn entries() -> Vec<Entry> {
    vec![
        Entry {
            card: Card {
                title: "One card for each emulator",
                icon: NavIcon::Controller,
                line: "Emulator Setup shows one card for each emulator: its name, a short state such as Ready or Needs setup, and which program Play starts. Installed emulators come first.",
                button: "Open Emulator Setup",
                route: Route::Section(Section::Emulators),
                limit: "Technical read-outs are under Advanced details. Emulators that were not found are in a closed section, Emulators you can add.",
            },
            find: "All Tools, then Emulator Setup.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "Emulator updates you can follow, cancel and undo",
                icon: NavIcon::Box,
                line: "Review update opens a window with the installed version, the new version, where it is installed and how to go back. The download shows how far it is and has a Cancel button.",
                button: "Open Emulator Setup",
                route: Route::Section(Section::Emulators),
                limit: "The download size is shown first if the publisher states it. Updated is said only after EmuWiz has read the new version; the old program is kept, and Undo puts it back.",
            },
            find: "Emulator Setup, at the bottom of the page: Check for emulator updates, then Review update.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "Another version of an emulator, side by side",
                icon: NavIcon::Stack,
                line: "Install the newest official release of PPSSPP next to the one you have, with its own settings and saves. Play stays on your version until you choose the other one.",
                button: "Open Emulator Setup",
                route: Route::Section(Section::Emulators),
                limit: "PPSSPP only, and separate only when you start it from EmuWiz: opened another way, it uses your normal settings and saves.",
            },
            find: "Emulator Setup, on the PPSSPP card: Another version, then Install another version.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "Save Centre shows saves, not settings files",
                icon: NavIcon::Disk,
                line: "Save Centre no longer lists a RetroArch core's settings and cache files as game saves. A console's own files are listed as System storage, and a file EmuWiz cannot place as Unknown.",
                button: "Open Save Centre",
                route: Route::Section(Section::Saves),
                limit: "This sorting is for RetroArch's save folder. In the GameCube and Wii core's own settings, cache, log, dump and screenshot folders, every file is left out.",
            },
            find: "Save Centre, in the sidebar.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "DAT Catalogues starts with a short summary",
                icon: NavIcon::Book,
                line: "Under Your catalogues, DAT Catalogues now says in a few lines what is working, what needs you, what is still to set up and what EmuWiz can fetch itself, with a Fetch now button.",
                button: "Open DAT Catalogues",
                route: Route::Section(Section::Dat),
                limit: "EmuWiz fetches only some catalogues itself. No-Intro and TOSEC packs are downloaded by you in a browser and added on this page.",
            },
            find: "DAT Catalogues, in the sidebar; the summary is in the first card.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "An interrupted rename has a way out",
                icon: NavIcon::Undo,
                line: "A rename that was interrupted is shown on a card at the top of Rename Games. Undo it puts every name and save back, and the games can be renamed again.",
                button: "Open Rename Games",
                route: Route::RenameGames,
                limit: "Nothing is undone by itself. Keeping the new names of a half-finished rename is not offered yet.",
            },
            find: "Rename Games; the card is there only after a rename was interrupted.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "The emulator you chose is the one that starts",
                icon: NavIcon::Controller,
                line: "When the emulator copy you chose cannot be found or is not ready, EmuWiz says so and does not start a different copy by itself. Use once is used up only by a start that really happened.",
                button: "Open your games",
                route: Route::Section(Section::Games),
                limit: "A start that was refused or failed leaves Use once in place. With several copies of xemu and none chosen, EmuWiz asks which one to use.",
            },
            find: "Game Library, open the game, then the Play area.",
            picture: None,
        },
        Entry {
            card: Card {
                title: "The Museum says which RetroArch and core Explore uses",
                icon: NavIcon::Magnifier,
                line: "Before Explore starts, the Museum names the RetroArch and the core it will use. It never swaps in another RetroArch or another build of the core by itself.",
                button: "Open ROSETTA Museum",
                route: Route::Tool(ToolPage::RosettaMuseum),
                limit: "Not said for MAME, PCSX2 or ScummVM exhibits. Each exhibit keeps two facts apart: what was checked in research, and whether it starts on this computer (Starts here).",
            },
            find: "ROSETTA Museum, open an exhibit, then Explore.",
            picture: None,
        },
    ]
}

/// One line each. Only changes a player can notice.
pub(super) fn smaller_improvements() -> &'static [&'static str] {
    &[
        "Emulators has a section Your own emulators: register an emulator EmuWiz does not list, such as a build you made yourself. It is used only when you choose it.",
        "When Play is not possible, the game's page says what is missing and, for most causes, the step to take.",
        "An emulator that started and then stopped with an error is reported in those words.",
        "A game whose drive is away says whether the drive is not connected or not answering, and offers Open Game Folders, which lists each folder and whether its drive can be reached.",
        "Save Centre can forget a disconnected drive with Forget this drive. Only EmuWiz's list changes: no save, backup or snapshot is deleted.",
        "Get a catalogue on a game's page opens DAT Catalogues at the catalogue for that game's system.",
        "Rename Games says before any check when none of the listed games' systems has a catalogue, and offers Tidy up names instead. A game no catalogue names can be given a title; its file keeps its name.",
        "A disc in an archive whose tracks all match one catalogue game exactly, and whose only difference is the cue sheet, now counts as verified and says so.",
        "First-time setup starts with one step, Choose my games folder, and the result of the search offers the next step. This is built and tested, but was not yet seen in a window.",
        "After Stop in Organise Library, EmuWiz says how many games were moved, how many were not touched, and whether Undo can put back what was moved.",
        "In Memory Cards, an empty card no longer shows a game's cover, and Back up, Export and Import first check the card's drive and say so when it is not answering or is disconnected.",
        "A game's cheats page lists the cheats RetroArch already has for it, each with its own switch, and says what to do in RetroArch when cheats that are on do not start with the game.",
        "For disk games of the Commodore 64 and 128, Amstrad CPC, Sharp X68000 and NEC PC-8801 in RetroArch, the launch page shows your saved disk, with Reset this game's changes and Use this one again.",
        "Systems that had no picture of their own now have a drawn stand-in, and Mr Wizzy has three faces in Ask Mr Wizzy: smiling, thinking and sorry.",
        "The question Upgrade your library database? now names the room the safety copy needs and where, and the button stays off while there is too little.",
        "When another copy of EmuWiz is in the way, automatic identification waits, tries again after 30 seconds and names the process it is waiting for.",
        "DAT Catalogues says where its games number comes from, and Game Library, How your library adds up, counts every record EmuWiz keeps: games shown, missing games, older versions and removed folders.",
        "Set up what my library is missing, on the Emulators page, now fetches the emulators it offers. Before, it answered for most of them that they could not be set up automatically.",
        "An emulator that Set up what my library is missing has fetched is named in the first line of the Emulators page (Downloaded by EmuWiz: …) and is not offered again.",
        "A fetched emulator is opened once with the button Open, its name, once to set it up. After you close it, Play can use PPSSPP; for PCSX2, RPCS3 and xemu EmuWiz says which BIOS or firmware is missing.",
        "The message Another copy of EmuWiz seems to be running no longer appears when only one EmuWiz is open: EmuWiz had mistaken its own short-lived helper programs for a second copy.",
        "A search of a very large folder no longer loses that folder's results because a file inside an archive mount was given a new file number; other folders are checked as strictly as before.",
        "A TOSEC pack you already use is no longer offered with “Use it” again when it is prepared again.",
        "For a system with no catalogue set up, Check My Games now starts with the button Import verification data…; the system's everyday name and the publisher's line are built and tested, not yet seen.",
        "Catalogues an older version filed under the wrong system by itself, such as the Apple IIGS lists under Apple II, are filed under the right one at the next start.",
        "For a list you filed under the wrong system yourself, its row offers a button, for example Use Apple IIGS, with Undo.",
        "Folders of Commodore CDTV games are now recognised under their usual names. This is built and tested, but was not yet seen in a window.",
        "Search for Games says which folder it is reading and how many files it has looked at so far.",
        "When a folder has been read, the search's card says so and that it is recording what was found, instead of going on saying Reading. This is built and tested, but was not yet seen in a window.",
        "While Search for Games runs you can go on browsing your library, and saving what it found is quicker than before.",
        "The red sentence that a change must wait for the search goes away once the search has ended.",
        "While games are being identified in the background you can search a folder, open Save Centre and pause the identification; results found so far are kept.",
    ]
}

/// Limits, plainly.
pub(super) fn what_to_know() -> &'static [&'static str] {
    &[
        "Picture styles for PlayStation 1, PlayStation 2, GameCube and Wii games are not offered in this build.",
        "A PlayStation 1 or 2, PSP, Xbox or Xbox 360 disc in a ZIP has a Play from ZIP button. A game was not yet seen playing this way.",
        "For PSP, Play from ZIP was seen to unpack the disc to a temporary copy and to remove the copy when the emulator closed; the other four systems were not tried.",
        "A disc is unpacked for play from a ZIP file only, not from a 7z or RAR file, and the temporary copy needs room on your drive.",
        "A Nintendo DS game inside a ZIP, 7z or RAR is not started, because its save would be lost.",
        "Play reports an emulator that stops with an error within a minute of starting. One that closes at once without an error is not reported, and DOSBox, ScummVM and Amiberry are not covered yet.",
        "EmuWiz fetches only some catalogues itself. No-Intro and TOSEC packs are downloaded by you in a browser; the one list it adds by itself is libretro's Sharp X68000 list.",
        "If you import the same TOSEC pack again from another folder (moved, or unpacked again elsewhere), EmuWiz asks once with “Use it” to change over to that copy; your choices are kept.",
        "EmuWiz can remember only a few imported TOSEC packs. If a further import is refused with “config exceeds”, there is no button yet to forget an older pack.",
        "A catalogue you filed under another system stays there until you press the button on its row, for example Use Apple IIGS; Undo takes the system off again.",
        "A catalogue EmuWiz filed by itself has no Undo button of its own.",
        "The notice of a catalogue EmuWiz filed by itself names Change… and Clear on the catalogue's row; the change is kept once you press Save under “Unsaved changes” above the list.",
        "A catalogue whose system you took off with Clear is listed only after Show all catalogues.",
        "EmuWiz renames or moves files only when you confirm it, or when you have ticked Organise newly confirmed games automatically. Undo puts them back.",
        "A 7z or RAR file is renamed only in Rename Games, and only when EmuWiz has matched it to one game and it is a single file on your own drive. The catalogue rename page, Organise and Repair leave its name alone.",
        "An emulator you registered yourself is started as you described it; EmuWiz cannot back up, restore or update it.",
        "The Play sessions & save history page only looks: a snapshot it shows as kept cannot be put back from that page yet.",
        "With Play with cheats in RetroArch, settings you change are not kept when you have no settings file yet.",
        "Renaming can still wait for a drive that does not answer.",
        "Renaming one game: while Preview or Rename is working on a large file or a slow drive, the window does not respond until it is done.",
        "A search of a very large library can take half an hour.",
        "After a very large folder has been read, recording what was found can take ten minutes or more, with nothing counting up.",
        "Until a search has finished or you cancel it, EmuWiz cannot save other changes to your library (a star, a title, a collection): it says so, and you make the change again afterwards.",
        "A star pressed during a search can look set although the red sentence says it was not saved. The sentence is right: press the star again after the search.",
        "While Search for Games runs, Save Centre can stay on Looking for your saves…; open it again when the search has finished.",
        "Cancel during Search for Games stops the reading at once, but what was already read in the folder in hand is still settled first.",
        "At the end of a search of a very large library, and after Cancel, saving can take a few minutes; the card says Saving what was found. and shows no numbers. What the search had already found is kept.",
        "A game folder that cannot be reached can be switched off with Disable on the Sources page, but it cannot be removed or pointed to its new place from the main window yet.",
        "MSX turbo R games are recognised and checked against your lists, but EmuWiz cannot start them yet: an emulator needs that computer’s own system files, which you would have to supply.",
        "A GX4000 cartridge in .cpr form is not recognised as a game file; raw .bin dumps in a folder named GX4000 are.",
        "A second version of an emulator is offered for PPSSPP only, with its own settings and saves; one that shares your existing settings and saves is not offered yet.",
        "If you open a second version another way, such as from your file manager or a shortcut of your own, it uses your normal settings and saves, and a newer version could change them.",
        "Save Centre does not list PSP saves yet, from your PPSSPP or from a second version of it, and EmuWiz keeps no copy of them before play.",
        "A version installed later starts with new, empty settings and saves, also after an Undo; the kept folder is not used again by itself.",
        "Installing a second version does not say beforehand how large the download is or where it is put; the size appears while it downloads, the place on its card afterwards.",
        "If you move the folder of an emulator that EmuWiz has updated before, EmuWiz refuses further updates there. Nothing is changed by the refusal.",
        "Emulator updates and their Undo are on the Emulator Setup page, not yet in History & Undo.",
        "An emulator's card does not say when an update is available; the list at the bottom of Emulator Setup does, after Check for emulator updates.",
        "Updating an emulator that is installed as a Flatpak is built, but was not tested in a window.",
        "A Download button for one emulator exists for PCSX2 and PPSSPP only: Download emulator on the Emulator Setup page, and Download PCSX2 or Download PPSSPP when you set up for a game.",
        "“Set up what my library is missing” fetches PCSX2, PPSSPP, RPCS3 and xemu. Flycast, RMG, mGBA and Amiberry you install yourself: Play does not use EmuWiz's own copy of those yet.",
        "“Set up what my library is missing” appears only when a system in your library has no emulator that can play it.",
        "An emulator fetched by “Set up what my library is missing” has no card of its own on the Emulators page yet, so it cannot be updated or removed there.",
        "A downloaded emulator must be opened once before Play can use it: EmuWiz offers the step, at the top of the Emulators page and of Emulator Setup, but does not do it by itself.",
        "For emulators whose start EmuWiz does not check itself, a tile can say Ready while a game's card still asks for setup. The game's card is the one that is right.",
        "Wii U: Play works only with a Cemu installed as a normal program. A Cemu that comes as an AppImage file can be listed and updated, but Play is off for it and says why.",
        "No screen offers to download Cemu.",
        "An emulator's channel, such as Stable, Beta or Nightly, is shown under Advanced details, but you cannot choose between channels yet.",
        "A RetroArch PlayStation memory card kept as a .srm file appears in Save Centre as a memory card and again as a game save for each save on it; it is the same file.",
        "Save Centre looks in your emulators' save folders. A RetroArch save kept beside its game may not be listed there; Rename Games still renames it with its game.",
    ]
}

/// The dev.10.6 cards, kept under "Earlier" now that dev.10.7 is in front.
pub(super) fn earlier_dev106_cards() -> Vec<Card> {
    vec![
        Card {
            title: "Saves stay with their games",
            icon: NavIcon::Disk,
            line: "When you rename or organise games, their saves move with them, also after Stop, a crash or Undo. EmuWiz tells you after an interrupted rename and never replaces a newer save.",
            button: "Open Organise Library",
            route: Route::Tool(ToolPage::FolderCheck),
            limit: "A game whose save EmuWiz cannot place with certainty is not moved, and the page says so. An emulator's own save folder is not covered.",
        },
        Card {
            title: "Undo an Organise run without waiting",
            icon: NavIcon::Undo,
            line: "Undo of an Organise run no longer freezes EmuWiz. It shows progress and can be stopped, and a run that was stopped is found again after a restart.",
            button: "Open Organise Library",
            route: Route::Tool(ToolPage::FolderCheck),
            limit: "Closing the window during an Undo asks first. Other library changes wait until it ends.",
        },
        Card {
            title: "Detect Systems and Identify Games ask only real questions",
            icon: NavIcon::Tag,
            line: "Folders whose name clearly says the system are recognised without asking. You are asked only about unclear folders, once per folder, so the number you see is the work that is left.",
            button: "Open Detect Systems",
            route: Route::FolderSystems,
            limit: "A system set this way is an assignment, not a verified game. A folder that mixes kinds of files, such as a CDTV one, may still ask.",
        },
        Card {
            title: "A game that cannot start says why",
            icon: NavIcon::Wrench,
            line: "When a game is there but cannot be started, EmuWiz says why and what to do, and names a missing disc track or the program a ZIP needs, instead of saying the file is missing.",
            button: "Open your games",
            route: Route::Section(Section::Games),
            limit: "A disc in a 7z or RAR file is not unpacked for play; only a disc in a ZIP is.",
        },
        Card {
            title: "The library shows its first cards sooner",
            icon: NavIcon::Clock,
            line: "The first cards of your library show sooner. The first start after this update builds an index once, which takes about twenty seconds on a large library.",
            button: "Open your games",
            route: Route::Section(Section::Games),
            limit: "That first start asks \"Upgrade your library database?\" and makes a backup first.",
        },
        Card {
            title: "Memory cards look like the cards they are",
            icon: NavIcon::Card,
            line: "Memory cards are drawn as their console's card, with the saves' own pictures, in Memory Cards, the Save Centre and a game's Saves & Backups.",
            button: "Open Memory Cards",
            route: Route::Tool(ToolPage::MemoryCards),
            limit: "",
        },
        Card {
            title: "One page for your game lists, and each game says if it is checked",
            icon: NavIcon::Book,
            line: "DAT Catalogues shows one set of numbers and says what each list does. A game's page says if it is checked and what step is missing.",
            button: "Open DAT Catalogues",
            route: Route::Section(Section::Dat),
            limit: "Catalogues are also fetched without a press: updates for those set to Every week by itself, and the Sharp X68000 list when it fits your games, unless you switch that off.",
        },
        Card {
            title: "RetroArch settings you change are kept",
            icon: NavIcon::Wrench,
            line: "Settings you change in RetroArch's own menu while playing a game started from EmuWiz are kept after you close it, even when your settings file is short.",
            button: "Open your games",
            route: Route::Section(Section::Games),
            limit: "With Play with cheats, nothing is kept when you have no settings file yet. Old settings backups lose their sign-in lines at first start; your live file is not touched.",
        },
    ]
}

/// The smaller improvements of dev.10.6, kept with its cards.
pub(super) fn earlier_dev106_smaller() -> &'static [&'static str] {
    &[
        "The library keeps its cards in place while the letters arrive, and never says 0 games while it is still loading.",
        "A drive that stops answering no longer freezes the Save Centre, Memory Cards or the Save manager: its saves stay listed, marked as not checked. Renaming can still wait for the drive.",
        "Home says when games are on a drive that is away or not answering, instead of showing a bare 0.",
        "An empty or unreadable library says so, with the step that helps.",
        "Checking emulator updates names what could not be checked, and leaves an AppImage that another program looks after alone.",
        "When a save drive refuses, EmuWiz names the folder and the setting.",
        "Undo of a patched Saturn copy takes it off the library at once.",
        "The Museum shows a cheat-list card on a game's page, straight to its codes.",
        "The Museum, Emulators and DAT Catalogues pages have their own pictures.",
        "Controller pages for PlayStation 1 and 2, and a PCSX2 BIOS that says which folder it uses.",
        "Pressing Reset or Remove on a DOS game no longer makes EmuWiz stop responding.",
        "When a game waits or cannot start, EmuWiz says why and shows the button that fixes it.",
        "With xemu, Use once is used up only when the chosen emulator really starts.",
        "When a Super Nintendo game has several saves, EmuWiz shows the date of each and marks the newest only when that is certain.",
        "Snes9x cheat files can be imported, including older ones.",
        "A game whose file is missing is no longer counted as ready to play.",
    ]
}

/// The dev.10.5 cards, kept under "Earlier" below those of dev.10.6.
pub(super) fn earlier_cards() -> Vec<Card> {
    vec![
        Card {
            title: "Research a game's hidden features",
            icon: NavIcon::Magnifier,
            line: "Ask an AI model that you run yourself to look for hidden menus and debug features in a disposable copy of a game.",
            button: "Open Research Centre",
            route: Route::Tool(ToolPage::ResearchCentre),
            limit: "Needs a model server you run yourself. Mega Drive games only for now. Nothing changes your game, and anything found is saved turned off.",
        },
        Card {
            title: "ROSETTA Museum",
            icon: NavIcon::Book,
            line: "Read what is known about a game's hidden content, with the evidence and the emulator limits beside each entry.",
            button: "Open ROSETTA Museum",
            route: Route::Tool(ToolPage::RosettaMuseum),
            limit: "A finding is shown only for the exact game file it was checked on; unproven ones are marked and never applied.",
        },
        Card {
            title: "Identify and organise your games",
            icon: NavIcon::Tag,
            line: "Redesigned pages to identify games, detect which system a folder is for, and organise your library.",
            button: "Open Identify Games",
            route: Route::Section(Section::Check),
            limit: "",
        },
        Card {
            title: "Make your own save editor",
            icon: NavIcon::Disk,
            line: "Give EmuWiz a few copies of a save and it works out where the values are, so you can edit lives, gold or items in a game that has no editor.",
            button: "Open Save Editor",
            route: Route::Tool(ToolPage::SaveEditor),
            limit: "",
        },
        Card {
            title: "PS2 cheats that keep your progress",
            icon: NavIcon::Sparkle,
            line: "Find and change values in a PlayStation 2 game and keep the result when you stop playing.",
            button: "Open Mods & Patches",
            route: Route::Section(Section::Mods),
            limit: "",
        },
        Card {
            title: "Flatpak emulators just launch",
            icon: NavIcon::Box,
            line: "Emulators installed as Flatpaks start from Play, and multi-disc games open on the right disc.",
            button: "Choose a game to play",
            route: Route::Section(Section::Launch),
            limit: "",
        },
        Card {
            title: "Fix broken links in your library",
            icon: NavIcon::Wrench,
            line: "When games were moved, links to them stop working. EmuWiz finds the files and repairs the links, with Undo.",
            button: "Open Setup & Doctor",
            route: Route::Section(Section::Setup),
            limit: "",
        },
        Card {
            title: "More emulators built in",
            icon: NavIcon::Controller,
            line: "Mesen, Hatari, Atari800, Caprice32 and Amiberry now work from EmuWiz like the others.",
            button: "See your emulators",
            route: Route::Section(Section::Emulators),
            limit: "",
        },
        Card {
            title: "Snes9x restore points",
            icon: NavIcon::Undo,
            line: "Go back to an earlier save of a Super Nintendo game. EmuWiz keeps the last ten by default.",
            button: "Open Saves & States",
            route: Route::Section(Section::Saves),
            limit: "",
        },
        Card {
            title: "Safer saves in RetroArch",
            icon: NavIcon::Card,
            line: "EmuWiz asks before an older save replaces a newer one, and every restore can be undone.",
            button: "Open Saves & States",
            route: Route::Section(Section::Saves),
            limit: "",
        },
        Card {
            title: "Amiga picture styles",
            icon: NavIcon::Palette,
            line: "Choose how an Amiga game looks, such as sharp pixels or a CRT screen.",
            button: "Open Graphics",
            route: Route::Tool(ToolPage::Graphics),
            limit: "",
        },
        Card {
            title: "Saturn patches and disc files",
            icon: NavIcon::Puzzle,
            line: "Apply a patch to a Saturn game or swap a disc file, keeping the original and an Undo.",
            button: "Open Mods & Patches",
            route: Route::Section(Section::Mods),
            limit: "",
        },
        Card {
            title: "Play history",
            icon: NavIcon::Clock,
            line: "See what you played and when. It stays on your computer, and you can turn it off or clear it.",
            button: "Open Settings",
            route: Route::Section(Section::Settings),
            limit: "",
        },
        Card {
            title: "Artwork and details found for you",
            icon: NavIcon::Picture,
            line: "Covers and game information come from several sources, in the order you prefer.",
            button: "Open Artwork",
            route: Route::Section(Section::Artwork),
            limit: "",
        },
        Card {
            title: "Smaller GameCube and Wii games",
            icon: NavIcon::Stack,
            line: "Turn a game into a smaller file that is checked to be identical, with Undo.",
            button: "Open Storage",
            route: Route::Section(Section::Storage),
            limit: "",
        },
        Card {
            title: "Game lists update themselves",
            icon: NavIcon::Book,
            line: "The lists EmuWiz uses to recognise your games refresh in the background.",
            button: "Open DAT Catalogues",
            route: Route::Section(Section::Dat),
            limit: "",
        },
    ]
}

/// Home's sentence under the heading: how much the page lists as new or
/// fixed (the cards in front and the smaller improvements).
fn home_sentence() -> String {
    format!(
        "{} things new or fixed in this build. The page also says what does not work yet.",
        dev108_lines().len()
    )
}

/// The card on Home that leads to the page. True when its button is pressed.
pub(super) fn home_card(ui: &mut egui::Ui) -> bool {
    let mut open = false;
    page_kit::card_frame(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(HEADING).size(page_kit::H2).strong());
                ui.label(RichText::new(home_sentence()).size(page_kit::BODY));
            });
            open = page_kit::primary_button(ui, "See what's new").clicked();
        });
    });
    ui.add_space(page_kit::GAP);
    open
}

/// The page: dev.10.7 in front, then smaller changes, what to know, and the
/// two earlier builds. Returns the route of the button that was pressed.
pub(super) fn show(ui: &mut egui::Ui) -> Option<Route> {
    let mut open = None;
    ui.label(RichText::new(HEADING).size(page_kit::H2).strong());
    for line in dev108_lines() {
        ui.label(RichText::new(format!("• {line}")).size(page_kit::BODY));
    }
    ui.add_space(page_kit::GAP);
    ui.label(RichText::new("What to know").size(page_kit::H3).strong());
    for line in what_to_know() {
        ui.label(RichText::new(format!("• {line}")).size(page_kit::BODY));
    }
    ui.add_space(page_kit::GAP);
    egui::CollapsingHeader::new(RichText::new("Earlier: dev.10.7").size(page_kit::H3))
        .id_salt("whats-new-earlier-dev107")
        .show(ui, |ui| {
            let items = entries();
            page_kit::card_grid(ui, "whats-new-front", 380.0, items.len(), |ui, index| {
                let item = &items[index];
                if let Some(bytes) = item.picture {
                    show_picture(ui, item.card.title, bytes);
                }
                if card_body(ui, &item.card, item.find) {
                    open = Some(item.card.route.clone());
                }
            });
            ui.add_space(page_kit::GAP);
            for line in smaller_improvements() {
                ui.label(RichText::new(format!("• {line}")).size(page_kit::BODY));
            }
        });
    egui::CollapsingHeader::new(RichText::new("Earlier: dev.10.6").size(page_kit::H3))
        .id_salt("whats-new-earlier-dev106")
        .show(ui, |ui| {
            if let Some(route) = grid(ui, "whats-new-dev106", &earlier_dev106_cards()) {
                open = Some(route);
            }
            ui.add_space(page_kit::GAP);
            for line in earlier_dev106_smaller() {
                ui.label(RichText::new(format!("• {line}")).size(page_kit::BODY));
            }
        });
    egui::CollapsingHeader::new(RichText::new("Earlier: dev.10.5").size(page_kit::H3))
        .id_salt("whats-new-earlier")
        .show(ui, |ui| {
            if let Some(route) = grid(ui, "whats-new-cards", &earlier_cards()) {
                open = Some(route);
            }
        });
    open
}

/// A screenshot of the feature, decoded once and kept as a texture.
fn show_picture(ui: &mut egui::Ui, name: &str, bytes: &'static [u8]) {
    let id = egui::Id::new(("whats-new-picture", name));
    let texture: Option<egui::TextureHandle> = ui.ctx().data_mut(|d| d.get_temp(id));
    let texture = texture.or_else(|| {
        let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [rgba.width() as usize, rgba.height() as usize],
            rgba.as_raw(),
        );
        let handle = ui.ctx().load_texture(
            format!("whats-new-{name}"),
            image,
            egui::TextureOptions::LINEAR,
        );
        ui.ctx().data_mut(|d| d.insert_temp(id, handle.clone()));
        Some(handle)
    });
    if let Some(texture) = texture {
        let width = ui.available_width().min(520.0);
        let height = width * texture.size()[1] as f32 / texture.size()[0] as f32;
        ui.add(egui::Image::new((texture.id(), egui::vec2(width, height))));
    }
}

/// One card: icon and title, the sentence, where to find it, its limit and
/// its button. True when the button was pressed.
fn card_body(ui: &mut egui::Ui, item: &Card, find: &str) -> bool {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
        paint_icon(
            ui.painter(),
            item.icon,
            rect,
            crate::ui::theme::blue::ACCENT,
        );
        // A row laid out sideways does not wrap a label by itself: a long
        // title made its card, and with it the whole page, wider than the
        // window. Asked to wrap, it breaks within the room beside the icon.
        ui.add(egui::Label::new(RichText::new(item.title).size(page_kit::H3).strong()).wrap());
    });
    ui.label(RichText::new(item.line).size(page_kit::BODY));
    if !find.is_empty() {
        ui.label(
            RichText::new(format!("Where: {find}"))
                .size(page_kit::SMALL)
                .color(crate::ui::theme::blue::SECONDARY_TEXT),
        );
    }
    if !item.limit.is_empty() {
        ui.label(
            RichText::new(format!("Limit: {}", item.limit))
                .size(page_kit::SMALL)
                .color(crate::ui::theme::blue::SECONDARY_TEXT),
        );
    }
    ui.add_space(8.0);
    page_kit::secondary_button(ui, item.button).clicked()
}

/// Large cards in a grid, each with an icon, one sentence and a button.
/// Returns the route of the button pressed. Shared by pages made of cards.
pub(super) fn grid(ui: &mut egui::Ui, id: &str, cards: &[Card]) -> Option<Route> {
    let mut open = None;
    page_kit::card_grid(ui, id, 380.0, cards.len(), |ui, index| {
        let item = &cards[index];
        if card_body(ui, item, "") {
            open = Some(item.route.clone());
        }
    });
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    const JARGON: [&str; 8] = [
        "CHD", "SHA", "journal", "schema", "hash", "PR #", "#1", "worker",
    ];

    fn plain(label: &str, text: &str) {
        for jargon in JARGON {
            assert!(
                !text.contains(jargon),
                "{label}: plain words only ({jargon})"
            );
        }
    }

    #[test]
    fn the_front_is_short_plain_and_says_where_to_look() {
        let items = entries();
        assert!(items.len() <= 8, "at most eight in front");
        for entry in &items {
            let card = &entry.card;
            assert!(!card.title.is_empty() && !card.button.is_empty());
            assert!(card.line.ends_with('.'), "{}: one sentence", card.title);
            assert!(card.line.len() <= 190, "{}: keep it short", card.title);
            assert!(card.limit.len() <= 190, "{}: short limit", card.title);
            assert!(
                !entry.find.is_empty(),
                "{}: says where to find it",
                card.title
            );
            assert!(
                entry.find.ends_with('.'),
                "{}: find is a sentence",
                card.title
            );
            for text in [card.title, card.line, card.limit, entry.find] {
                plain(card.title, text);
            }
            assert!(
                !card.line.to_lowercase().contains("fast")
                    && !card.title.to_lowercase().contains("fast"),
                "{}: no speed claim that was not measured",
                card.title
            );
        }
        let mut titles: Vec<_> = items.iter().map(|e| e.card.title).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), items.len(), "no two entries share a title");
    }

    #[test]
    fn smaller_improvements_and_limits_are_one_plain_line_each() {
        let lines = smaller_improvements()
            .iter()
            .chain(dev108_lines())
            .chain(what_to_know())
            .chain(earlier_dev106_smaller());
        for line in lines {
            assert!(line.ends_with('.') && line.len() <= 200, "{line}");
            plain("line", line);
        }
        assert!(!what_to_know().is_empty());
    }

    #[test]
    fn every_earlier_card_is_still_plain_and_distinct() {
        let cards = earlier_cards();
        for item in &cards {
            assert!(!item.title.is_empty() && !item.button.is_empty());
            assert!(item.line.ends_with('.'), "{}: one sentence", item.title);
            assert!(item.line.len() <= 170, "{}: keep it short", item.title);
            for text in [item.title, item.line, item.limit] {
                plain(item.title, text);
            }
        }
        let mut titles: Vec<_> = cards.iter().map(|c| c.title).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), cards.len(), "no two cards share a title");
    }

    /// The dev.10.6 cards under "Earlier" keep the rules they had in front.
    #[test]
    fn the_dev106_cards_under_earlier_are_plain_and_distinct() {
        let cards = earlier_dev106_cards();
        assert!(!cards.is_empty() && !earlier_dev106_smaller().is_empty());
        for item in &cards {
            assert!(!item.title.is_empty() && !item.button.is_empty());
            assert!(item.line.ends_with('.'), "{}: one sentence", item.title);
            assert!(item.line.len() <= 190, "{}: keep it short", item.title);
            assert!(item.limit.len() <= 190, "{}: short limit", item.title);
            for text in [item.title, item.line, item.limit] {
                plain(item.title, text);
            }
        }
        let mut titles: Vec<_> = cards.iter().map(|c| c.title).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), cards.len(), "no two cards share a title");
    }

    /// Everything one frame of `add` draws as text.
    fn drawn(mut add: impl FnMut(&mut egui::Ui)) -> Vec<String> {
        let context = egui::Context::default();
        let output = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 8000.0),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, &mut add);
            },
        );
        super::super::tests::text(&output)
    }

    /// The page was wider than the window: a long card title did not wrap, its
    /// card grew past its column, and every line below then wrapped at that
    /// wider width and was cut off at the right edge. Drawn here at the widths
    /// the page has beside the navigation in a 1280 and a 1920 window and at
    /// those full widths, with both "Earlier" sections opened.
    #[test]
    fn the_page_is_never_wider_than_the_room_it_is_given() {
        for width in [1000.0_f32, 1280.0, 1640.0, 1920.0] {
            let context = egui::Context::default();
            crate::gui_v2::readable_style(&context);
            let (mut used, mut room) = (0.0_f32, 0.0_f32);
            for _ in 0..3 {
                let _ = context.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 900.0),
                        )),
                        ..Default::default()
                    },
                    |context| {
                        // Both "Earlier" sections are drawn as when opened.
                        context.memory_mut(|memory| memory.set_everything_is_visible(true));
                        egui::CentralPanel::default().show(context, |ui| {
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                room = ui.max_rect().right();
                                let _ = show(ui);
                                used = ui.min_rect().right();
                            });
                        });
                    },
                );
            }
            assert!(
                room > 0.0 && room <= width,
                "at {width} the room was {room}"
            );
            assert!(
                used <= room + 0.5,
                "at {width} the page used {used} of {room}"
            );
        }
    }

    /// Home said "New in this build" while the page said "New in dev.10.6".
    /// Both name the build with the same words, Home's number is what the
    /// page lists as new or fixed, and both earlier builds are still there.
    #[test]
    fn home_and_the_page_name_the_same_build() {
        assert_eq!(HEADING, "New in dev.10.8");
        let home = drawn(|ui| {
            home_card(ui);
        });
        let page = drawn(|ui| {
            show(ui);
        });
        for (place, texts) in [("Home", &home), ("the page", &page)] {
            assert!(
                texts.iter().any(|text| text == HEADING),
                "{place}: {texts:?}"
            );
        }
        let count = dev108_lines().len();
        let start = format!("{count} things new or fixed in this build.");
        assert!(home_sentence().starts_with(&start), "{}", home_sentence());
        assert!(home.contains(&home_sentence()), "{home:?}");
        for heading in [
            "What to know",
            "Earlier: dev.10.7",
            "Earlier: dev.10.6",
            "Earlier: dev.10.5",
        ] {
            assert!(
                page.iter().any(|text| text == heading),
                "{heading}: {page:?}"
            );
        }
    }

    /// "Open Graphics" once opened the page that explains pasted emulator
    /// settings. The button's words and the page it opens are the same thing.
    #[test]
    fn the_amiga_picture_styles_card_opens_the_graphics_page() {
        let cards = earlier_cards();
        let card = cards
            .iter()
            .find(|card| card.title == "Amiga picture styles")
            .expect("the Amiga picture styles card");
        assert_eq!(card.button, "Open Graphics");
        assert_eq!(card.route, Route::Tool(ToolPage::Graphics));
        assert_eq!(ToolPage::Graphics.title(), "Graphics");
    }
}
