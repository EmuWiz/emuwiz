//! EmuWiz's own painted banner scene: a night sky, a lit sun, neon hills and a
//! mystery cartridge turning into a named one. Drawn with shapes, so it is
//! original art that scales cleanly and ships no picture file.
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke, pos2, vec2};

use super::theme::blue;

/// Fixed star field, as fractions of the scene.
const STARS: [(f32, f32, f32); 18] = [
    (0.03, 0.18, 1.4),
    (0.09, 0.42, 1.0),
    (0.14, 0.10, 1.8),
    (0.22, 0.30, 1.0),
    (0.28, 0.08, 1.2),
    (0.35, 0.36, 1.6),
    (0.41, 0.16, 1.0),
    (0.48, 0.28, 1.3),
    (0.55, 0.07, 1.7),
    (0.61, 0.33, 1.0),
    (0.66, 0.14, 1.2),
    (0.72, 0.45, 1.0),
    (0.78, 0.09, 1.5),
    (0.83, 0.25, 1.0),
    (0.88, 0.12, 1.9),
    (0.92, 0.38, 1.1),
    (0.96, 0.20, 1.3),
    (0.51, 0.50, 0.9),
];

fn hill(painter: &egui::Painter, rect: Rect, peaks: &[(f32, f32)], fill: Color32, edge: Color32) {
    let at = |x: f32, y: f32| {
        pos2(
            rect.left() + rect.width() * x,
            rect.top() + rect.height() * y,
        )
    };
    let points: Vec<Pos2> = peaks.iter().map(|(x, y)| at(*x, *y)).collect();
    let mut mesh = egui::Mesh::default();
    for (index, point) in points.iter().enumerate() {
        mesh.colored_vertex(*point, fill);
        mesh.colored_vertex(pos2(point.x, rect.bottom()), fill);
        if index > 0 {
            let base = (index as u32 - 1) * 2;
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base + 2, base + 1, base + 3);
        }
    }
    painter.add(Shape::mesh(mesh));
    painter.add(Shape::line(points, Stroke::new(1.5_f32, edge)));
}

fn cartridge(painter: &egui::Painter, centre: Pos2, size: f32, edge: Color32, named: bool) {
    let body = Rect::from_center_size(centre, vec2(size * 0.82, size));
    painter.rect_filled(body.expand(5.0), 10, edge.gamma_multiply(0.18));
    painter.rect_filled(body, 7, blue::CARD_SURFACE_TOP);
    painter.rect_stroke(
        body,
        7,
        Stroke::new(2.0_f32, edge),
        egui::StrokeKind::Inside,
    );
    let label = Rect::from_min_max(
        body.min + vec2(size * 0.1, size * 0.14),
        body.max - vec2(size * 0.1, size * 0.28),
    );
    painter.rect_filled(label, 4, edge.gamma_multiply(0.35));
    if named {
        for (row, width) in [(0.25, 0.8), (0.5, 0.62), (0.75, 0.42)] {
            let y = label.top() + label.height() * row;
            painter.line_segment(
                [
                    pos2(label.left() + label.width() * 0.1, y),
                    pos2(label.left() + label.width() * width, y),
                ],
                Stroke::new(3.0_f32, blue::PRIMARY_TEXT),
            );
        }
    } else {
        painter.text(
            label.center(),
            egui::Align2::CENTER_CENTER,
            "?",
            egui::FontId::proportional(size * 0.34),
            blue::PRIMARY_TEXT,
        );
    }
    for tooth in 0..5 {
        let x = body.left() + size * 0.14 + size * 0.13 * tooth as f32;
        painter.rect_filled(
            Rect::from_min_size(
                pos2(x, body.bottom() - size * 0.17),
                vec2(size * 0.06, size * 0.12),
            ),
            1,
            edge.gamma_multiply(0.7),
        );
    }
}

/// The painted night scene with the owner's Mr Wizzy, the same file Home uses.
const HERO_JPG: &[u8] = include_bytes!("../../assets/emuwiz_home_hero.jpg");

#[derive(Clone)]
enum Hero {
    Loading(Arc<Mutex<Receiver<Option<egui::ColorImage>>>>),
    Ready(egui::TextureHandle),
    Unavailable,
}

/// The picture, decoded once on a worker. `None` until then.
fn hero(context: &egui::Context) -> Option<egui::TextureHandle> {
    let id = egui::Id::new("emuwiz-scene-hero");
    let art = context
        .data(|data| data.get_temp::<Hero>(id))
        .unwrap_or_else(|| {
            let (sender, receiver) = mpsc::channel();
            let repaint = context.clone();
            let started = std::thread::Builder::new()
                .name("emuwiz-scene-hero".into())
                .spawn(move || {
                    let image =
                        image::load_from_memory_with_format(HERO_JPG, image::ImageFormat::Jpeg)
                            .ok()
                            .map(|image| {
                                let image = image.into_rgba8();
                                egui::ColorImage::from_rgba_unmultiplied(
                                    [image.width() as usize, image.height() as usize],
                                    image.as_raw(),
                                )
                            });
                    let _ = sender.send(image);
                    repaint.request_repaint();
                });
            match started {
                Ok(_) => Hero::Loading(Arc::new(Mutex::new(receiver))),
                Err(_) => Hero::Unavailable,
            }
        });
    let next = match &art {
        Hero::Loading(receiver) => match receiver
            .lock()
            .map_or(Err(TryRecvError::Disconnected), |receiver| {
                receiver.try_recv()
            }) {
            Ok(Some(image)) => Hero::Ready(context.load_texture(
                "emuwiz-scene-hero",
                image,
                egui::TextureOptions::LINEAR,
            )),
            Err(TryRecvError::Empty) => art,
            Ok(None) | Err(TryRecvError::Disconnected) => Hero::Unavailable,
        },
        Hero::Ready(_) | Hero::Unavailable => art,
    };
    let texture = match &next {
        Hero::Ready(texture) => Some(texture.clone()),
        _ => None,
    };
    context.data_mut(|data| data.insert_temp(id, next));
    texture
}

/// A banner picture on the right of `rect`: the painted scene, cropped round
/// Mr Wizzy's face and faded in from the left, with the two cartridges before
/// it. Falls back to the drawn scene until the picture is ready.
pub(crate) fn paint_banner_art(ui: &egui::Ui, rect: Rect) {
    let Some(texture) = hero(ui.ctx()) else {
        paint_scene(ui.painter(), rect);
        return;
    };
    let painter = ui
        .painter()
        .with_clip_rect(ui.painter().clip_rect().intersect(rect));
    let size = texture.size_vec2();
    let width = (rect.width() * 0.7).max(rect.width().min(520.0));
    let image = Rect::from_min_max(pos2(rect.right() - width, rect.top()), rect.max);
    // The share of the picture's height that keeps its shape at this width,
    // centred on the face.
    let tall = (image.height() / width * size.x / size.y).min(1.0);
    let top = (0.34 - tall / 2.0).clamp(0.0, 1.0 - tall);
    painter.add(
        egui::epaint::RectShape::filled(image, 12, Color32::WHITE).with_texture(
            texture.id(),
            Rect::from_min_max(pos2(0.0, top), pos2(1.0, top + tall)),
        ),
    );
    super::page_kit::paint_gradient(
        &painter,
        Rect::from_min_max(image.min, pos2(image.left() + width * 0.35, image.bottom())),
        &[blue::CARD_SURFACE_TOP, Color32::TRANSPARENT],
    );
    if width > 620.0 {
        let size = (image.height() * 0.6).min(70.0);
        let y = image.center().y;
        let left = image.left() + width * 0.2;
        cartridge(&painter, pos2(left, y), size, blue::VIOLET, false);
        painter.text(
            pos2(left + size * 0.95, y),
            egui::Align2::CENTER_CENTER,
            "\u{bb}",
            egui::FontId::proportional(size * 0.7),
            blue::CYAN,
        );
        cartridge(&painter, pos2(left + size * 1.9, y), size, blue::CYAN, true);
    }
}

/// The drawn scene, filling `rect`.
pub(crate) fn paint_scene(painter: &egui::Painter, rect: Rect) {
    let painter = painter.with_clip_rect(painter.clip_rect().intersect(rect));
    for (x, y, radius) in STARS {
        painter.circle_filled(
            pos2(
                rect.left() + rect.width() * x,
                rect.top() + rect.height() * y,
            ),
            radius,
            blue::PRIMARY_TEXT.gamma_multiply(0.7),
        );
    }
    let sun = pos2(
        rect.left() + rect.width() * 0.8,
        rect.top() + rect.height() * 0.52,
    );
    let radius = rect.height() * 0.34;
    for (grow, strength) in [(2.1, 0.05), (1.6, 0.09), (1.25, 0.16)] {
        painter.circle_filled(sun, radius * grow, blue::MAGENTA.gamma_multiply(strength));
    }
    painter.circle_filled(sun, radius, blue::MAGENTA.gamma_multiply(0.75));
    hill(
        &painter,
        rect,
        &[
            (0.3, 1.0),
            (0.52, 0.55),
            (0.62, 0.72),
            (0.76, 0.46),
            (0.9, 0.78),
            (1.0, 0.6),
        ],
        blue::VIOLET.gamma_multiply(0.45),
        blue::VIOLET,
    );
    hill(
        &painter,
        rect,
        &[
            (0.15, 1.05),
            (0.42, 0.82),
            (0.56, 0.93),
            (0.7, 0.74),
            (0.86, 0.95),
            (1.0, 0.82),
        ],
        blue::APP_BACKGROUND,
        blue::CYAN.gamma_multiply(0.8),
    );
    if rect.width() > 260.0 {
        let size = (rect.height() * 0.66).min(86.0);
        let y = rect.center().y;
        let left = rect.left() + rect.width() * 0.16;
        cartridge(&painter, pos2(left, y), size, blue::VIOLET, false);
        painter.text(
            pos2(left + size * 0.95, y),
            egui::Align2::CENTER_CENTER,
            "\u{bb}",
            egui::FontId::proportional(size * 0.7),
            blue::CYAN,
        );
        cartridge(&painter, pos2(left + size * 1.9, y), size, blue::CYAN, true);
    }
}
