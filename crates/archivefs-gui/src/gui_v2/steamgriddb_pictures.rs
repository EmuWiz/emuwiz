//! SteamGridDB on a game's page: the background and logo already chosen or
//! saved, and "Choose artwork", where the person searches, picks the game and
//! picks a picture. The pick is stored as their own choice, which no automatic
//! fetch replaces. One game at a time, and nothing is asked until a button is
//! pressed.

use super::library::Game;
use super::media_sources::MediaIndex;
use archivefs_core::app_dirs::config_dir;
use archivefs_core::metadata_aggregation::{AssetKind, Provider};
use archivefs_core::metadata_engine::{
    assets::{AssetCache, AssetDownloader},
    default_engine_root,
    evidence::{GameKey, strip_catalogue_tags},
    http::{EngineTransport, UreqEngineTransport},
    keys::load_provider_key_files,
    limiter::{LimitedEngineTransport, Priority, RequestLimiter},
    now_unix,
    policy::load_policy,
    provider::{AssetReference, ScrapeOutcome},
    providers::steamgriddb::{CREDIT, Choice, SteamGridDb},
    store::MetadataStore,
};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

const KINDS: [(AssetKind, &str); 4] = [
    (AssetKind::CoverFront, "Cover"),
    (AssetKind::HeroBackground, "Background"),
    (AssetKind::Logo, "Logo"),
    (AssetKind::Icon, "Icon"),
];
const PREVIEW_EDGE: u32 = 320;
const BANNER_EDGE: u32 = 1920;

type Transport = fn(&Path) -> Box<dyn EngineTransport>;

fn provider_transport(engine_root: &Path) -> Box<dyn EngineTransport> {
    Box::new(LimitedEngineTransport::new(
        UreqEngineTransport::new(),
        RequestLimiter::shared(engine_root),
        Provider::SteamGridDb,
        Priority::Foreground,
    ))
}

/// Where artwork and keys are kept, and how the provider is reached.
#[derive(Clone)]
struct Places {
    engine: PathBuf,
    config: PathBuf,
    transport: Transport,
}

/// The game a choice is stored for.
#[derive(Clone)]
struct Target {
    path: PathBuf,
    sha1: Option<String>,
}

enum Ask {
    Games(String),
    Pictures(String, AssetKind),
    Keep(Target, AssetKind, Choice),
    Automatic(Target, AssetKind),
    /// A cover on this computer, used where it is.
    Here(Target, AssetKind, PathBuf),
}

enum Answer {
    Games(Vec<(String, String)>),
    Pictures(AssetKind, Vec<(Choice, Option<egui::ColorImage>)>),
    Stored(&'static str),
    Failed(String),
}

fn explain(outcome: ScrapeOutcome) -> String {
    match outcome {
        ScrapeOutcome::NotConfigured { detail }
        | ScrapeOutcome::RateLimited { detail, .. }
        | ScrapeOutcome::Unavailable { detail } => detail,
        _ => "SteamGridDB gave no answer.".to_string(),
    }
}

fn decode(bytes: &[u8], edge: u32) -> Option<egui::ColorImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    reader.limits(limits);
    let picture = reader.decode().ok()?;
    let picture = if picture.width() > edge || picture.height() > edge {
        picture.thumbnail(edge, edge)
    } else {
        picture
    }
    .to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [picture.width() as usize, picture.height() as usize],
        picture.as_raw(),
    ))
}

/// The record a game's metadata is read from, so a choice is found again.
fn record_key(store: &MetadataStore, target: &Target) -> Result<GameKey, String> {
    Ok(match store.find(target.sha1.as_deref(), &target.path)? {
        Some(record) => record.key,
        None => target
            .sha1
            .as_deref()
            .and_then(GameKey::from_sha1)
            .unwrap_or_else(|| {
                store.key_since_renames(GameKey::from_path(&target.path), &target.path)
            }),
    })
}

fn answer(places: &Places, ask: Ask) -> Answer {
    // Searching sends the game's name: not when the person has said no.
    if matches!(ask, Ask::Games(_) | Ask::Pictures(..) | Ask::Keep(..))
        && !load_policy(&places.engine)
            .is_ok_and(|policy| policy.has_consent(Provider::SteamGridDb))
    {
        return Answer::Failed(
            "SteamGridDB is not allowed to be sent game names. Allow it on Sources & \
             Providers, under Which providers are asked."
                .to_string(),
        );
    }
    let key = load_provider_key_files(&places.engine).and_then(|files| {
        let path = files.steamgriddb_key_file;
        super::steamgriddb_panel::read_key(Some(&places.config), path.as_deref())
    });
    let transport = (places.transport)(&places.engine);
    let provider = SteamGridDb::new(transport.as_ref(), key);
    let store = MetadataStore::new(&places.engine);
    match ask {
        Ask::Games(title) => match provider.search(&title) {
            Ok(games) => Answer::Games(games),
            Err(outcome) => Answer::Failed(explain(outcome)),
        },
        Ask::Pictures(game_id, kind) => match provider.choices(&game_id, kind) {
            Ok(choices) => Answer::Pictures(
                kind,
                choices
                    .into_iter()
                    .map(|choice| {
                        let preview = provider
                            .preview(&choice)
                            .ok()
                            .and_then(|bytes| decode(&bytes, PREVIEW_EDGE));
                        (choice, preview)
                    })
                    .collect(),
            ),
            Err(outcome) => Answer::Failed(explain(outcome)),
        },
        Ask::Keep(target, kind, choice) => {
            let kept = record_key(&store, &target).and_then(|key| {
                let cache = AssetCache::new(&places.engine);
                let reference = AssetReference {
                    kind,
                    url: choice.url,
                    region: None,
                };
                let file = AssetDownloader::new(&cache, transport.as_ref())
                    .download(&key, Provider::SteamGridDb, &reference, None)
                    .map_err(|error| format!("the picture was not saved: {}", error.detail()))?;
                let now = now_unix();
                store.update(&key, |record| {
                    record.set_manual_asset(kind, &file, now);
                    Ok(())
                })?;
                store.link_path(&target.path, &key)
            });
            match kept {
                Ok(()) => Answer::Stored("Saved as your choice."),
                Err(why) => Answer::Failed(why),
            }
        }
        Ask::Here(target, kind, picture) => {
            let kept = record_key(&store, &target).and_then(|key| {
                if !picture.is_file() {
                    return Err("That picture is not there any more.".to_string());
                }
                let now = now_unix();
                store.update(&key, |record| {
                    record.set_manual_asset(kind, &picture, now);
                    Ok(())
                })?;
                store.link_path(&target.path, &key)
            });
            match kept {
                Ok(()) => Answer::Stored("Saved as your choice."),
                Err(why) => Answer::Failed(why),
            }
        }
        Ask::Automatic(target, kind) => {
            let cleared = record_key(&store, &target).and_then(|key| {
                store.update(&key, |record| {
                    record.clear_manual_asset(kind);
                    Ok(())
                })
            });
            match cleared {
                Ok(()) => Answer::Stored("Your choice was removed."),
                Err(why) => Answer::Failed(why),
            }
        }
    }
}

pub(super) struct State {
    places: Option<Places>,
    game: Option<i64>,
    query: String,
    games: Vec<(String, String)>,
    picked: Option<(String, String)>,
    kind: AssetKind,
    pictures: Vec<(Choice, Option<egui::TextureHandle>)>,
    note: Option<String>,
    working: Option<(i64, mpsc::Receiver<Answer>)>,
    /// "Get artwork for this game", from every provider in the set order.
    pub(super) fetch: super::get_artwork::State,
    /// The page's background and logo, by file.
    banner: [Banner; 2],
}

#[derive(Default)]
struct Banner {
    path: Option<PathBuf>,
    loading: Option<mpsc::Receiver<Option<egui::ColorImage>>>,
    texture: Option<egui::TextureHandle>,
}

impl Banner {
    fn texture(
        &mut self,
        context: &egui::Context,
        wanted: Option<&Path>,
    ) -> Option<egui::TextureHandle> {
        if self.path.as_deref() != wanted {
            *self = Self {
                path: wanted.map(Path::to_path_buf),
                ..Self::default()
            };
            if let Some(path) = self.path.clone() {
                let (send, receive) = mpsc::channel();
                let context = context.clone();
                std::thread::spawn(move || {
                    let picture = std::fs::read(&path)
                        .ok()
                        .and_then(|bytes| decode(&bytes, BANNER_EDGE));
                    let _ = send.send(picture);
                    context.request_repaint();
                });
                self.loading = Some(receive);
            }
        }
        if let Some(picture) = self.loading.as_ref().and_then(|wait| wait.try_recv().ok()) {
            self.loading = None;
            self.texture = picture.map(|picture| {
                context.load_texture("game-banner", picture, egui::TextureOptions::LINEAR)
            });
        }
        self.texture.clone()
    }
}

impl Default for State {
    fn default() -> Self {
        Self::at(
            default_engine_root()
                .ok()
                .zip(config_dir().ok())
                .map(|(engine, config)| Places {
                    engine,
                    config,
                    transport: provider_transport,
                }),
        )
    }
}

fn target(game: &Game) -> Target {
    Target {
        path: game.archive.absolute_path.clone(),
        sha1: game
            .dat_exact_hashes
            .as_ref()
            .and_then(|hashes| hashes.sha1.clone()),
    }
}

impl State {
    fn at(places: Option<Places>) -> Self {
        Self {
            places,
            game: None,
            query: String::new(),
            games: Vec::new(),
            picked: None,
            kind: AssetKind::CoverFront,
            pictures: Vec::new(),
            note: None,
            working: None,
            fetch: Default::default(),
            banner: Default::default(),
        }
    }

    /// Starts afresh for another game. An answer still on its way is for the
    /// game it was asked about and is dropped.
    fn turn_to(&mut self, id: i64, title: &str) {
        if self.game == Some(id) {
            return;
        }
        self.game = Some(id);
        self.query = strip_catalogue_tags(title);
        self.games.clear();
        self.picked = None;
        self.pictures.clear();
        self.note = None;
        self.working = None;
    }

    fn ask(&mut self, context: &egui::Context, ask: Ask) {
        let (Some(places), Some(game)) = (self.places.clone(), self.game) else {
            return;
        };
        let (send, receive) = mpsc::channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let _ = send.send(answer(&places, ask));
            context.request_repaint();
        });
        self.note = None;
        self.working = Some((game, receive));
    }

    /// Takes an answer in. `true` when a stored choice changed.
    fn receive(&mut self, context: &egui::Context) -> bool {
        let Some((game, working)) = &self.working else {
            return false;
        };
        let answer = match working.try_recv() {
            Ok(answer) => answer,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                Answer::Failed("That stopped. Try again.".to_string())
            }
        };
        let current = self.game == Some(*game);
        self.working = None;
        if !current {
            return false;
        }
        match answer {
            Answer::Games(games) => {
                if games.is_empty() {
                    self.note = Some("SteamGridDB knows no game by that name.".to_string());
                }
                self.games = games;
                self.picked = None;
                self.pictures.clear();
            }
            Answer::Pictures(kind, pictures) => {
                if pictures.is_empty() {
                    self.note = Some("SteamGridDB has no picture of that kind.".to_string());
                }
                self.kind = kind;
                self.pictures = pictures
                    .into_iter()
                    .map(|(choice, picture)| {
                        let texture = picture.map(|picture| {
                            context.load_texture(
                                choice.preview.clone(),
                                picture,
                                egui::TextureOptions::LINEAR,
                            )
                        });
                        (choice, texture)
                    })
                    .collect();
            }
            Answer::Stored(note) => {
                self.note = Some(note.to_string());
                return true;
            }
            Answer::Failed(why) => self.note = Some(why),
        }
        false
    }

    /// The background across the top of the page with the logo over it, when
    /// they are stored. Nothing is drawn otherwise.
    pub(super) fn banner(&mut self, ui: &mut egui::Ui, game: &Game, index: Option<&MediaIndex>) {
        let resolved = index.map(|index| index.resolved_for(game));
        let file = |kind| {
            resolved
                .as_ref()
                .and_then(|resolved| resolved.artwork.get(&kind))
                .map(|candidate| candidate.path.clone())
        };
        let hero = file(AssetKind::HeroBackground);
        let logo = file(AssetKind::Logo);
        let context = ui.ctx().clone();
        let [hero_slot, logo_slot] = &mut self.banner;
        let hero = hero_slot.texture(&context, hero.as_deref());
        let logo = logo_slot.texture(&context, logo.as_deref());
        let width = ui.available_width().min(ui.clip_rect().width());
        let area = match &hero {
            Some(_) => {
                let height = (width * 0.25).clamp(90.0, 220.0);
                Some(ui.allocate_space(egui::vec2(width, height)).1)
            }
            None if logo.is_some() => Some(ui.allocate_space(egui::vec2(width, 90.0)).1),
            None => None,
        };
        let Some(area) = area else {
            return;
        };
        if let Some(hero) = hero {
            // Fill the strip, cutting what does not fit from both sides.
            let size = hero.size_vec2();
            let scale = (area.width() / size.x).max(area.height() / size.y);
            let shown = area.size() / (size * scale);
            let uv = egui::Rect::from_center_size(egui::pos2(0.5, 0.5), shown);
            ui.painter()
                .image(hero.id(), area, uv, egui::Color32::WHITE);
        }
        if let Some(logo) = logo {
            let size = logo.size_vec2();
            let scale = (area.width() * 0.4 / size.x).min(area.height() * 0.7 / size.y);
            let drawn = size * scale;
            let corner = egui::pos2(area.left() + 12.0, area.bottom() - 10.0 - drawn.y);
            let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
            ui.painter().image(
                logo.id(),
                egui::Rect::from_min_size(corner, drawn),
                uv,
                egui::Color32::WHITE,
            );
        }
    }

    /// "Choose artwork" for this game. `true` when a choice was stored or
    /// removed, so the page's pictures must be read again.
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        index: Option<&super::media_sources::MediaIndex>,
        screenscraper: Option<
            archivefs_core::identity_source::screenscraper::ScreenScraperCredentials,
        >,
    ) -> bool {
        self.turn_to(
            game.archive.id,
            without_extension(&game.title, &game.archive.absolute_path),
        );
        let mut changed = self.receive(ui.ctx());
        let idle = self.working.is_none();
        let mut ask = None;
        egui::CollapsingHeader::new("Get or choose artwork")
            .id_salt(("steamgriddb-choose", game.archive.id))
            .show(ui, |ui| {
                changed |= self.fetch.show(ui, game, index, screenscraper);
                for (kind, name) in [
                    (AssetKind::CoverFront, "cover"),
                    (AssetKind::Screenshot, "screenshot"),
                ] {
                    let Some((picture, chosen)) =
                        index.and_then(|index| index.picture_set_aside(game.archive.id, kind))
                    else {
                        continue;
                    };
                    let label = if chosen {
                        format!("Stop using this {name}")
                    } else {
                        ui.label(format!(
                            "The {name} beside this game is not shown, because the same picture \
                             is saved for several unrelated games."
                        ));
                        "Use it anyway".to_string()
                    };
                    if ui.add_enabled(idle, egui::Button::new(label)).clicked() {
                        ask = Some(if chosen {
                            Ask::Automatic(target(game), kind)
                        } else {
                            Ask::Here(target(game), kind, picture.to_path_buf())
                        });
                    }
                }
                ui.separator();
                ui.label(
                    "Searches SteamGridDB for this game. Only the words in the box are sent. \
                     Set up your key on Sources & Providers first.",
                );
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.query).desired_width(320.0));
                    let ready = idle && !self.query.trim().is_empty();
                    if ui.add_enabled(ready, egui::Button::new("Search")).clicked() {
                        ask = Some(Ask::Games(self.query.trim().to_string()));
                    }
                    if !idle {
                        ui.spinner();
                        ui.label("Working…");
                    }
                });
                if !self.games.is_empty() {
                    ui.label("Which game is it?");
                    ui.horizontal_wrapped(|ui| {
                        for (id, name) in self.games.iter().take(12) {
                            let chosen = self.picked.as_ref().is_some_and(|(p, _)| p == id);
                            if ui.selectable_label(chosen, name).clicked() {
                                self.picked = Some((id.clone(), name.clone()));
                                self.pictures.clear();
                            }
                        }
                    });
                }
                if let Some((game_id, _)) = &self.picked {
                    ui.horizontal_wrapped(|ui| {
                        for (kind, label) in KINDS {
                            if ui.add_enabled(idle, egui::Button::new(label)).clicked() {
                                ask = Some(Ask::Pictures(game_id.clone(), kind));
                            }
                        }
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    for (choice, texture) in &self.pictures {
                        let button = match texture {
                            Some(texture) => egui::Button::image(
                                egui::Image::new(texture).max_size(egui::vec2(180.0, 180.0)),
                            ),
                            None => egui::Button::new("Picture without a preview"),
                        };
                        if ui.add_enabled(idle, button).clicked() {
                            ask = Some(Ask::Keep(target(game), self.kind, choice.clone()));
                        }
                    }
                });
                if !self.pictures.is_empty()
                    && ui
                        .add_enabled(idle, egui::Button::new("Go back to the automatic picture"))
                        .clicked()
                {
                    ask = Some(Ask::Automatic(target(game), self.kind));
                }
                if let Some(note) = &self.note {
                    ui.add(egui::Label::new(note).wrap());
                }
                ui.add(egui::Label::new(egui::RichText::new(CREDIT).weak()).wrap());
            });
        if let Some(ask) = ask {
            self.ask(ui.ctx(), ask);
        }
        changed
    }
}

/// A title that is still the file's name, without the file's extension: the
/// search words are the game, not its format.
fn without_extension<'a>(title: &'a str, file: &std::path::Path) -> &'a str {
    file.extension()
        .and_then(|extension| extension.to_str())
        .and_then(|extension| title.strip_suffix(extension))
        .and_then(|rest| rest.strip_suffix('.'))
        .unwrap_or(title)
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::metadata_engine::http::{HttpReply, HttpRequest};
    use archivefs_core::metadata_engine::keys::{save_provider_key_files, store_private_key_in};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot a whole picture";

    struct Fake;
    impl EngineTransport for Fake {
        fn get(&self, request: &HttpRequest<'_>) -> Result<HttpReply, String> {
            let body = if request.url.contains("/search/autocomplete/") {
                br#"{"success":true,"data":[{"id":7,"name":"A Game"}]}"#.to_vec()
            } else {
                PNG.to_vec()
            };
            Ok(HttpReply {
                status: 200,
                retry_after_seconds: None,
                validator: None,
                content_range_start: None,
                body: Box::new(std::io::Cursor::new(body)),
            })
        }
    }

    #[test]
    fn a_chosen_picture_is_stored_as_the_persons_own_and_can_be_removed() {
        let root = tempfile::tempdir().unwrap();
        let engine = root.path().join("engine");
        let config = root.path().join("config");
        std::fs::create_dir_all(&engine).unwrap();
        std::fs::create_dir(&config).unwrap();
        let key = store_private_key_in(&config, Provider::SteamGridDb, "not-a-real-key").unwrap();
        let mut files = load_provider_key_files(&engine).unwrap();
        files.steamgriddb_key_file = Some(key);
        save_provider_key_files(&engine, &files).unwrap();
        let places = Places {
            engine: engine.clone(),
            config,
            transport: |_| Box::new(Fake),
        };
        let Answer::Games(games) = answer(&places, Ask::Games("A Game".to_string())) else {
            panic!("expected games");
        };
        assert_eq!(games, [("7".to_string(), "A Game".to_string())]);
        let target = Target {
            path: root.path().join("game.rom"),
            sha1: None,
        };
        let choice = Choice {
            url: "https://cdn2.steamgriddb.com/grid/a.png".to_string(),
            preview: "https://cdn2.steamgriddb.com/grid/a.png".to_string(),
        };
        let kind = AssetKind::CoverFront;
        let kept = answer(&places, Ask::Keep(target.clone(), kind, choice));
        assert!(matches!(kept, Answer::Stored(_)));
        let store = MetadataStore::new(&engine);
        let record = store.find(None, &target.path).unwrap().unwrap();
        let file = record.manual_assets[&kind].path.clone();
        assert_eq!(std::fs::read(&file).unwrap(), PNG);
        // What the game's page is drawn from picks that file.
        let mut shown = Default::default();
        archivefs_core::metadata_engine::store::add_candidates(
            &record,
            &AssetCache::new(&engine),
            &load_policy(&engine).unwrap(),
            &mut shown,
        );
        let shown = archivefs_core::metadata_aggregation::resolve(shown);
        assert_eq!(shown.artwork[&kind].path, file);
        let cleared = answer(&places, Ask::Automatic(target.clone(), kind));
        assert!(matches!(cleared, Answer::Stored(_)));
        let record = store.find(None, &target.path).unwrap().unwrap();
        assert!(!record.manual_assets.contains_key(&kind));
        assert!(file.is_file(), "the picture itself is kept");
    }

    #[test]
    fn a_picture_beside_the_game_can_be_chosen_where_it_is_and_given_up_again() {
        for kind in [AssetKind::CoverFront, AssetKind::Screenshot] {
            chosen_and_given_up(kind);
        }
    }

    fn chosen_and_given_up(kind: AssetKind) {
        let root = tempfile::tempdir().unwrap();
        let engine = root.path().join("engine");
        std::fs::create_dir_all(&engine).unwrap();
        let places = Places {
            engine: engine.clone(),
            config: root.path().join("config"),
            // Nothing is asked of a provider, and no permission is needed.
            transport: |_| Box::new(Fake),
        };
        let picture = root.path().join("covers/game.png");
        let target = Target {
            path: root.path().join("game.rom"),
            sha1: None,
        };
        let choose = || answer(&places, Ask::Here(target.clone(), kind, picture.clone()));
        assert!(matches!(choose(), Answer::Failed(_)), "no such file");
        std::fs::create_dir_all(picture.parent().unwrap()).unwrap();
        std::fs::write(&picture, PNG).unwrap();
        assert!(matches!(choose(), Answer::Stored(_)));
        let store = MetadataStore::new(&engine);
        let record = store.find(None, &target.path).unwrap().unwrap();
        assert_eq!(record.manual_assets[&kind].path, picture);
        let given_up = answer(&places, Ask::Automatic(target.clone(), kind));
        assert!(matches!(given_up, Answer::Stored(_)));
        let record = store.find(None, &target.path).unwrap().unwrap();
        assert!(!record.manual_assets.contains_key(&kind));
        assert_eq!(std::fs::read(&picture).unwrap(), PNG);
    }

    #[test]
    fn another_game_starts_afresh_and_takes_no_answer_meant_for_the_last() {
        let mut state = State::at(None);
        state.turn_to(1, "First Game (USA)");
        assert_eq!(state.query, "First Game");
        let (send, receive) = mpsc::channel();
        state.working = Some((1, receive));
        state.turn_to(2, "Second");
        assert!(state.working.is_none());
        assert!(send.send(Answer::Stored("late")).is_err());
        assert!(!state.receive(&egui::Context::default()));
        assert_eq!(state.note, None);
    }

    #[test]
    fn the_search_words_leave_out_the_file_extension() {
        let file = std::path::Path::new("/games/Example Game (USA).md");
        assert_eq!(
            without_extension("Example Game (USA).md", file),
            "Example Game (USA)"
        );
        assert_eq!(without_extension("Example Game", file), "Example Game");
    }
}
