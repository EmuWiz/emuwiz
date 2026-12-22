//! A PS2 save's picture. The save folder holds `icon.sys` (which names the
//! icon file) and that file, a small textured 3D model. This draws the model
//! once, in software, from the front: a still picture of the save's own icon.
//! Nothing is written anywhere.

use super::vmu::VmuIcon;

/// Side of the drawn picture, in pixels.
pub const SIDE: usize = 64;
const TEXTURE: usize = 128;

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn i16_at(bytes: &[u8], at: usize) -> Option<i16> {
    Some(i16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

/// The icon file's name, as `icon.sys` gives it for the normal (list) view.
pub fn icon_file_name(icon_sys: &[u8]) -> Option<String> {
    if !icon_sys.starts_with(b"PS2D") {
        return None;
    }
    let field = icon_sys.get(0x104..0x104 + 64)?;
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    let name = std::str::from_utf8(&field[..end]).ok()?;
    (!name.is_empty() && !name.contains(['/', '\\'])).then(|| name.to_string())
}

/// The 128x128 texture as RGBA, uncompressed or run-length compressed.
fn texture(ico: &[u8], at: usize, kind: u32) -> Option<Vec<[u8; 4]>> {
    let mut pixels: Vec<u16> = Vec::with_capacity(TEXTURE * TEXTURE);
    if kind & 8 == 0 {
        for n in 0..TEXTURE * TEXTURE {
            pixels.push(i16_at(ico, at + n * 2)? as u16);
        }
    } else {
        let size = u32_at(ico, at)? as usize;
        let data = ico.get(at + 4..at + 4 + size)?;
        let mut cursor = 0usize;
        while pixels.len() < TEXTURE * TEXTURE && cursor + 2 <= data.len() {
            let code = u16::from_le_bytes([data[cursor], data[cursor + 1]]);
            cursor += 2;
            if code >= 0xFF00 {
                for _ in 0..(0x1_0000 - usize::from(code)) {
                    let value = data.get(cursor..cursor + 2)?;
                    pixels.push(u16::from_le_bytes([value[0], value[1]]));
                    cursor += 2;
                }
            } else {
                let value = data.get(cursor..cursor + 2)?;
                let value = u16::from_le_bytes([value[0], value[1]]);
                cursor += 2;
                pixels.extend(std::iter::repeat_n(value, usize::from(code)));
            }
        }
        if pixels.len() < TEXTURE * TEXTURE {
            return None;
        }
    }
    let scale = |bits: u16| ((bits & 31) as u8) << 3 | ((bits & 31) as u8) >> 2;
    Some(
        pixels
            .iter()
            .take(TEXTURE * TEXTURE)
            .map(|v| [scale(*v), scale(*v >> 5), scale(*v >> 10), 255])
            .collect(),
    )
}

struct Vertex {
    x: f32,
    y: f32,
    z: f32,
    u: f32,
    v: f32,
    colour: [u8; 4],
}

/// Draws the model (first shape) once. `None` for anything that is not a
/// well-formed icon file.
pub fn render(name: &str, ico: &[u8]) -> Option<VmuIcon> {
    if u32_at(ico, 0)? != 0x0001_0000 {
        return None;
    }
    let shapes = u32_at(ico, 4)? as usize;
    let kind = u32_at(ico, 8)?;
    let count = u32_at(ico, 16)? as usize;
    if !(1..=64).contains(&shapes) || count == 0 || count > 20_000 || !count.is_multiple_of(3) {
        return None;
    }
    let stride = shapes * 8 + 8 + 4 + 4;
    let mut vertices = Vec::with_capacity(count);
    for n in 0..count {
        let at = 20 + n * stride;
        let fixed = |offset: usize| Some(f32::from(i16_at(ico, at + offset)?) / 4096.0);
        let tail = at + shapes * 8 + 8;
        vertices.push(Vertex {
            x: fixed(0)?,
            y: fixed(2)?,
            z: fixed(4)?,
            u: f32::from(i16_at(ico, tail)?) / 4096.0,
            v: f32::from(i16_at(ico, tail + 2)?) / 4096.0,
            colour: ico.get(tail + 4..tail + 8)?.try_into().ok()?,
        });
    }
    // The animation block sits between the vertices and the texture.
    let mut at = 20 + count * stride;
    let frames = u32_at(ico, at + 16)? as usize;
    at += 20;
    for _ in 0..frames {
        let keys = u32_at(ico, at + 4)? as usize;
        at = at.checked_add(8 + keys.checked_mul(8)?)?;
    }
    let texture = if kind & 4 != 0 {
        texture(ico, at, kind)?
    } else {
        vec![[255, 255, 255, 255]; TEXTURE * TEXTURE]
    };

    let (mut low, mut high) = ([f32::MAX; 2], [f32::MIN; 2]);
    for vertex in &vertices {
        for (axis, value) in [vertex.x, vertex.y].into_iter().enumerate() {
            low[axis] = low[axis].min(value);
            high[axis] = high[axis].max(value);
        }
    }
    let extent = (high[0] - low[0]).max(high[1] - low[1]).max(f32::EPSILON);
    let to_screen = |vertex: &Vertex| {
        (
            (vertex.x - (low[0] + high[0]) / 2.0) / extent * (SIDE as f32 - 4.0)
                + SIDE as f32 / 2.0,
            // The model's y axis points down the screen.
            (vertex.y - (low[1] + high[1]) / 2.0) / extent * (SIDE as f32 - 4.0)
                + SIDE as f32 / 2.0,
        )
    };
    let mut rgba = vec![0u8; SIDE * SIDE * 4];
    let mut depth = vec![f32::MAX; SIDE * SIDE];
    for triangle in vertices.chunks_exact(3) {
        let points: Vec<(f32, f32)> = triangle.iter().map(to_screen).collect();
        let area = (points[1].0 - points[0].0) * (points[2].1 - points[0].1)
            - (points[2].0 - points[0].0) * (points[1].1 - points[0].1);
        if area.abs() < 1e-6 {
            continue;
        }
        let (min_x, max_x) = (
            points
                .iter()
                .map(|p| p.0)
                .fold(f32::MAX, f32::min)
                .floor()
                .max(0.0) as usize,
            (points.iter().map(|p| p.0).fold(f32::MIN, f32::max).ceil() as usize).min(SIDE - 1),
        );
        let (min_y, max_y) = (
            points
                .iter()
                .map(|p| p.1)
                .fold(f32::MAX, f32::min)
                .floor()
                .max(0.0) as usize,
            (points.iter().map(|p| p.1).fold(f32::MIN, f32::max).ceil() as usize).min(SIDE - 1),
        );
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let weight = |a: (f32, f32), b: (f32, f32)| {
                    ((b.0 - a.0) * (py - a.1) - (b.1 - a.1) * (px - a.0)) / area
                };
                let w = [
                    weight(points[1], points[2]),
                    weight(points[2], points[0]),
                    weight(points[0], points[1]),
                ];
                if w.iter().any(|w| *w < 0.0) {
                    continue;
                }
                let z: f32 = (0..3).map(|i| w[i] * triangle[i].z).sum();
                if z >= depth[y * SIDE + x] {
                    continue;
                }
                let u: f32 = (0..3).map(|i| w[i] * triangle[i].u).sum();
                let v: f32 = (0..3).map(|i| w[i] * triangle[i].v).sum();
                let tx = ((u.clamp(0.0, 0.999) * TEXTURE as f32) as usize).min(TEXTURE - 1);
                let ty = ((v.clamp(0.0, 0.999) * TEXTURE as f32) as usize).min(TEXTURE - 1);
                let texel = texture[ty * TEXTURE + tx];
                let shade = |channel: usize| {
                    let light: f32 = (0..3)
                        .map(|i| w[i] * f32::from(triangle[i].colour[channel]))
                        .sum();
                    ((f32::from(texel[channel]) * light / 128.0).min(255.0)) as u8
                };
                depth[y * SIDE + x] = z;
                rgba[(y * SIDE + x) * 4..(y * SIDE + x) * 4 + 4].copy_from_slice(&[
                    shade(0),
                    shade(1),
                    shade(2),
                    255,
                ]);
            }
        }
    }
    Some(VmuIcon {
        save_name: name.to_string(),
        frames: vec![rgba],
        speed: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-triangle icon: a red-textured triangle covering the middle.
    fn tiny_icon() -> Vec<u8> {
        let mut ico = Vec::new();
        for word in [0x0001_0000u32, 1, 7, 0, 3] {
            ico.extend_from_slice(&word.to_le_bytes());
        }
        for (x, y) in [(-2000i16, -2000i16), (2000, -2000), (0, 2000)] {
            for value in [x, y, 0, 0, 0, 0, 4096, 0, 0, 0] {
                ico.extend_from_slice(&value.to_le_bytes());
            }
            ico.extend_from_slice(&[128, 128, 128, 255]);
        }
        for word in [1u32, 1, 0, 0, 0] {
            ico.extend_from_slice(&word.to_le_bytes());
        }
        for _ in 0..TEXTURE * TEXTURE {
            ico.extend_from_slice(&0x001Fu16.to_le_bytes());
        }
        ico
    }

    #[test]
    fn a_model_is_drawn_with_its_texture_and_empty_corners_stay_clear() {
        let icon = render("BESLES-00000", &tiny_icon()).unwrap();
        assert_eq!(icon.frames[0].len(), SIDE * SIDE * 4);
        let centre = &icon.frames[0][((SIDE / 2) * SIDE + SIDE / 2) * 4..][..4];
        assert_eq!(centre, &[255, 0, 0, 255]);
        assert_eq!(icon.frames[0][3], 0);
    }

    #[test]
    fn something_that_is_not_an_icon_file_shows_nothing() {
        assert!(render("x", b"not an icon").is_none());
        assert!(render("x", &tiny_icon()[..100]).is_none());
        assert_eq!(icon_file_name(b"nope"), None);
    }

    /// An `icon.sys` naming `icon_name` as its icon file.
    fn icon_sys(icon_name: &str) -> Vec<u8> {
        let mut sys = vec![0u8; 0x104 + 64];
        sys[..4].copy_from_slice(b"PS2D");
        sys[0x104..0x104 + icon_name.len()].copy_from_slice(icon_name.as_bytes());
        sys
    }

    #[test]
    fn a_folder_card_shows_the_pictures_of_its_saves_and_passes_over_bad_ones() {
        let dir = tempfile::tempdir().unwrap();
        let card = dir.path().join("Mcd001");
        let make = |name: &str, icon_name: &str, icon: Option<&[u8]>| {
            let save = card.join(name);
            std::fs::create_dir_all(&save).unwrap();
            std::fs::write(save.join("icon.sys"), icon_sys(icon_name)).unwrap();
            if let Some(icon) = icon {
                std::fs::write(save.join(icon_name), icon).unwrap();
            }
        };
        make("BESLES-00000", "list.ico", Some(&tiny_icon()));
        make("BESLES-11111", "list.ico", Some(b"not an icon"));
        make("BESLES-22222", "list.ico", None);
        // An icon file that is a link to somewhere else is not followed.
        make("BESLES-33333", "list.ico", None);
        std::os::unix::fs::symlink(
            card.join("BESLES-00000/list.ico"),
            card.join("BESLES-33333/list.ico"),
        )
        .unwrap();
        let icons = crate::memory_card_manager::read_icons(
            &card,
            crate::memory_card_manager::CardFormat::Pcsx2Folder,
        )
        .unwrap();
        assert_eq!(icons.len(), 1, "{icons:?}");
        assert_eq!(icons[0].save_name, "BESLES-00000");
        assert_eq!(icons[0].frames[0].len(), SIDE * SIDE * 4);
        // Nothing was written into the card folder.
        assert!(!card.join("BESLES-00000/_written").exists());
    }
}
