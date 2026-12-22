//! Composição das camadas na CPU, dividida entre os núcleos por faixas de linhas.
//!
//! O CasparCG original usa OpenGL 4.5, que não existe no macOS. Para um canal HD de teste a CPU
//! dá conta e o resultado é idêntico em qualquer máquina.

use crate::frame::{mul255, ColorAdjust, Image, Item};
use crate::transform::Mat3;
use rayon::prelude::*;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Blend {
    #[default]
    Normal,
    Lighten,
    Darken,
    Multiply,
    Average,
    Add,
    Subtract,
    Difference,
    Negation,
    Exclusion,
    Screen,
    Overlay,
    SoftLight,
    HardLight,
    ColorDodge,
    ColorBurn,
}

const BLENDS: [(&str, Blend); 16] = [
    ("normal", Blend::Normal),
    ("lighten", Blend::Lighten),
    ("darken", Blend::Darken),
    ("multiply", Blend::Multiply),
    ("average", Blend::Average),
    ("add", Blend::Add),
    ("subtract", Blend::Subtract),
    ("difference", Blend::Difference),
    ("negation", Blend::Negation),
    ("exclusion", Blend::Exclusion),
    ("screen", Blend::Screen),
    ("overlay", Blend::Overlay),
    ("soft_light", Blend::SoftLight),
    ("hard_light", Blend::HardLight),
    ("color_dodge", Blend::ColorDodge),
    ("color_burn", Blend::ColorBurn),
];

impl Blend {
    pub fn parse(name: &str) -> Option<Blend> {
        BLENDS.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|b| b.1)
    }

    pub fn name(self) -> &'static str {
        BLENDS.iter().find(|b| b.1 == self).map_or("normal", |b| b.0)
    }

    fn channel(self, base: f32, top: f32) -> f32 {
        let hard = |b: f32, t: f32| if t < 0.5 { 2.0 * b * t } else { 1.0 - 2.0 * (1.0 - b) * (1.0 - t) };
        let v = match self {
            Blend::Normal => top,
            Blend::Lighten => base.max(top),
            Blend::Darken => base.min(top),
            Blend::Multiply => base * top,
            Blend::Average => (base + top) / 2.0,
            Blend::Add => base + top,
            Blend::Subtract => base + top - 1.0,
            Blend::Difference => (base - top).abs(),
            Blend::Negation => 1.0 - (1.0 - base - top).abs(),
            Blend::Exclusion => base + top - 2.0 * base * top,
            Blend::Screen => 1.0 - (1.0 - base) * (1.0 - top),
            Blend::Overlay => hard(top, base),
            Blend::HardLight => hard(base, top),
            Blend::SoftLight if top < 0.5 => 2.0 * base * top + base * base * (1.0 - 2.0 * top),
            Blend::SoftLight => base.sqrt() * (2.0 * top - 1.0) + 2.0 * base * (1.0 - top),
            Blend::ColorDodge if top >= 1.0 => 1.0,
            Blend::ColorDodge => base / (1.0 - top),
            Blend::ColorBurn if top <= 0.0 => 0.0,
            Blend::ColorBurn => 1.0 - (1.0 - base) / top,
        };
        v.clamp(0.0, 1.0)
    }
}

/// Itens de uma camada e como ela entra no canal.
pub struct LayerItems {
    pub items: Vec<Item>,
    pub blend: Blend,
    /// O alpha desta camada recorta a próxima, e ela mesma não aparece.
    pub is_key: bool,
}

impl PartialEq for LayerItems {
    fn eq(&self, other: &LayerItems) -> bool {
        self.blend == other.blend && self.is_key == other.is_key && self.items == other.items
    }
}

pub fn render(layers: &[LayerItems], width: usize, height: usize) -> Image {
    let mut out = Image::uninit(width, height);
    out.data.par_chunks_mut(width * 4 * 16).for_each(|c| c.fill(0));
    let mut key: Option<Image> = None;
    for layer in layers {
        let additive = layer.items.iter().any(|i| i.additive);
        if !additive && !layer.is_key && key.is_none() && layer.blend == Blend::Normal {
            layer.items.iter().for_each(|i| draw(&mut out, i));
            continue;
        }
        let mut group = Image::uninit(width, height);
        group.data.par_chunks_mut(width * 4 * 16).for_each(|c| c.fill(0));
        layer.items.iter().for_each(|i| draw(&mut group, i));
        if let Some(k) = key.take() {
            group.data.par_chunks_mut(width * 4).zip(k.data.par_chunks(width * 4)).for_each(|(g, k)| {
                for (g, k) in g.chunks_exact_mut(4).zip(k.chunks_exact(4)) {
                    g.iter_mut().for_each(|c| *c = mul255(*c as u32, k[3] as u32) as u8);
                }
            });
        }
        if layer.is_key {
            key = Some(group);
            continue;
        }
        let blend = layer.blend;
        out.data.par_chunks_mut(width * 4).zip(group.data.par_chunks(width * 4)).for_each(|(d, s)| {
            for (d, s) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
                if s[3] == 0 {
                    continue;
                }
                if blend == Blend::Normal {
                    over(d, [s[0], s[1], s[2], s[3]]);
                } else {
                    blend_over(d, s, blend);
                }
            }
        });
    }
    out
}

#[inline(always)]
fn over(d: &mut [u8], s: [u8; 4]) {
    let ia = 255 - s[3] as u32;
    for c in 0..4 {
        d[c] = (s[c] as u32 + mul255(d[c] as u32, ia)).min(255) as u8;
    }
}

fn blend_over(d: &mut [u8], s: &[u8], mode: Blend) {
    let (da, sa) = (d[3] as f32 / 255.0, s[3] as f32 / 255.0);
    for c in 0..3 {
        let (dp, sp) = (d[c] as f32 / 255.0, s[c] as f32 / 255.0);
        let base = if da > 0.0 { dp / da } else { 0.0 };
        let mixed = mode.channel(base.min(1.0), (sp / sa).min(1.0));
        let v = sp * (1.0 - da) + dp * (1.0 - sa) + mixed * sa * da;
        d[c] = (v * 255.0 + 0.5) as u8;
    }
    d[3] = ((sa + da * (1.0 - sa)) * 255.0 + 0.5) as u8;
}

/// Deslocamento em pixels, se a matriz só move a imagem, sem escala, por uma quantidade inteira.
fn pixel_offset(m: &Mat3, src: &Image, w: usize, h: usize) -> Option<(isize, isize)> {
    let (w, h, sw, sh) = (w as f64, h as f64, src.width as f64, src.height as f64);
    let expected = Mat3([[sw / w, 0.0, m.0[0][2]], [0.0, sh / h, m.0[1][2]], [0.0, 0.0, 1.0]]);
    if m.0.iter().flatten().zip(expected.0.iter().flatten()).any(|(a, b)| (a - b).abs() > 1e-9) {
        return None;
    }
    let (x, y) = (m.0[0][2] * w, m.0[1][2] * h);
    let whole = |v: f64| (v - v.round()).abs() < 1e-6 && v.abs() < 1e6;
    (whole(x) && whole(y)).then(|| (x.round() as isize, y.round() as isize))
}

fn draw(out: &mut Image, item: &Item) {
    let opacity = (item.opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
    if opacity == 0 {
        return;
    }
    let (w, h) = (out.width, out.height);
    let src = &*item.image;
    let plain = item.color == ColorAdjust::default();
    if plain && item.clips.is_empty() {
        if let Some(offset) = pixel_offset(&item.matrix, src, w, h) {
            return draw_aligned(out, src, offset, opacity, item.additive);
        }
    }
    let Some(inv) = item.matrix.inverse() else { return };
    // Recortes: matriz da tela para o espaço do recorte, e o retângulo nele.
    let mut clips = Vec::with_capacity(item.clips.len());
    for c in &item.clips {
        let Some(m) = c.space.inverse() else { return };
        clips.push((m, c.rect));
    }

    let (mut x0, mut y0, mut x1, mut y1) = (0.0, 0.0, w as f64, h as f64);
    if item.matrix.0[2] == [0.0, 0.0, 1.0] {
        let pts = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].map(|(x, y)| item.matrix.apply(x, y));
        let min = |f: fn(&(f64, f64)) -> f64| pts.iter().map(f).fold(f64::MAX, f64::min);
        let max = |f: fn(&(f64, f64)) -> f64| pts.iter().map(f).fold(f64::MIN, f64::max);
        x0 = (min(|p| p.0) * w as f64).floor().max(x0);
        x1 = (max(|p| p.0) * w as f64).ceil().min(x1);
        y0 = (min(|p| p.1) * h as f64).floor().max(y0);
        y1 = (max(|p| p.1) * h as f64).ceil().min(y1);
    }
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
    let lut = (!plain).then(|| ColorLut::new(&item.color));
    let (sw, sh) = (src.width as f64, src.height as f64);

    out.data[y0 * w * 4..y1 * w * 4].par_chunks_mut(w * 4).enumerate().for_each(|(row, line)| {
        let py = ((y0 + row) as f64 + 0.5) / h as f64;
        'pixel: for x in x0..x1 {
            let px = (x as f64 + 0.5) / w as f64;
            for (m, r) in &clips {
                let (cx, cy) = m.apply(px, py);
                if cx < r[0] || cy < r[1] || cx >= r[2] || cy >= r[3] {
                    continue 'pixel;
                }
            }
            let (u, v) = inv.apply(px, py);
            if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                continue;
            }
            let mut s = sample(src, u * sw, v * sh);
            if s[3] == 0 {
                continue;
            }
            if let Some(lut) = &lut {
                s = lut.apply(s);
            }
            if opacity != 255 {
                s = s.map(|c| mul255(c as u32, opacity) as u8);
            }
            let d = &mut line[x * 4..x * 4 + 4];
            if item.additive {
                for c in 0..4 {
                    d[c] = d[c].saturating_add(s[c]);
                }
            } else {
                over(d, s);
            }
        }
    });
}

/// Caminho rápido: imagem sem escala, em uma posição inteira.
fn draw_aligned(out: &mut Image, src: &Image, (dx, dy): (isize, isize), opacity: u32, additive: bool) {
    // Trecho visível no destino, em pixels.
    let span = |offset: isize, len: usize, limit: usize| {
        (offset.clamp(0, limit as isize) as usize, (offset + len as isize).clamp(0, limit as isize) as usize)
    };
    let ((x0, x1), (y0, y1)) = (span(dx, src.width, out.width), span(dy, src.height, out.height));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let (row, src_row) = (out.width * 4, src.width * 4);
    let (sx, sy) = ((x0 as isize - dx) as usize * 4, (y0 as isize - dy) as usize);
    let lines = src.data[sy * src_row..].par_chunks(src_row);
    out.data[y0 * row..y1 * row].par_chunks_mut(row).zip(lines).with_min_len(16).for_each(|(d, s)| {
        let d = &mut d[x0 * 4..x1 * 4];
        let s = &s[sx..][..d.len()];
        if additive || opacity != 255 {
            for (d, s) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
                let s: [u8; 4] = std::array::from_fn(|c| mul255(s[c] as u32, opacity) as u8);
                if additive {
                    for c in 0..4 {
                        d[c] = d[c].saturating_add(s[c]);
                    }
                } else {
                    over(d, s);
                }
            }
        } else if src.opaque {
            d.copy_from_slice(s);
        } else {
            over_line(d, s);
        }
    });
}

/// Sobrepõe uma linha. Templates são quase só trechos vazios ou opacos, resolvidos em blocos de 16 pixels.
fn over_line(d: &mut [u8], s: &[u8]) {
    for (d, s) in d.chunks_mut(64).zip(s.chunks(64)) {
        if s.iter().fold(0, |a, v| a | v) == 0 {
            continue;
        }
        if s.chunks_exact(4).fold(255, |a, p| a & p[3]) == 255 {
            d.copy_from_slice(s);
            continue;
        }
        for (d, s) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
            over(d, [s[0], s[1], s[2], s[3]]);
        }
    }
}

/// Amostragem bilinear. `x` e `y` em pixels da imagem.
#[inline(always)]
fn sample(img: &Image, x: f64, y: f64) -> [u8; 4] {
    let fx = ((x - 0.5) * 256.0).round().max(0.0) as usize;
    let fy = ((y - 0.5) * 256.0).round().max(0.0) as usize;
    let (x0, y0) = ((fx >> 8).min(img.width - 1), (fy >> 8).min(img.height - 1));
    let (x1, y1) = ((x0 + 1).min(img.width - 1), (y0 + 1).min(img.height - 1));
    let (ax, ay) = ((fx & 255) as u32, (fy & 255) as u32);
    let at = |x: usize, y: usize| {
        let i = (y * img.width + x) * 4;
        &img.data[i..i + 4]
    };
    if ax | ay == 0 {
        let p = at(x0, y0);
        return [p[0], p[1], p[2], p[3]];
    }
    let (a, b, c, d) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    std::array::from_fn(|i| {
        let top = a[i] as u32 * (256 - ax) + b[i] as u32 * ax;
        let bottom = c[i] as u32 * (256 - ax) + d[i] as u32 * ax;
        ((top * (256 - ay) + bottom * ay + (1 << 15)) >> 16) as u8
    })
}

struct ColorLut {
    adjust: ColorAdjust,
    levels: [f32; 256],
}

impl ColorLut {
    fn new(c: &ColorAdjust) -> ColorLut {
        let [min_in, max_in, gamma, min_out, max_out] = c.levels;
        let levels = std::array::from_fn(|i| {
            let v = ((i as f64 / 255.0 - min_in).max(0.0) / (max_in - min_in).max(1e-6)).min(1.0);
            (min_out + (max_out - min_out) * v.powf(1.0 / gamma.max(1e-6))) as f32
        });
        ColorLut { adjust: *c, levels }
    }

    /// Mesma ordem do shader original: níveis, brilho/saturação/contraste e inversão.
    fn apply(&self, s: [u8; 4]) -> [u8; 4] {
        let a = s[3] as f32 / 255.0;
        let mut c: [f32; 3] = std::array::from_fn(|i| {
            self.levels[((s[i] as f32 / a) + 0.5).min(255.0) as usize]
        });
        let adj = &self.adjust;
        c = c.map(|v| v * adj.brightness as f32);
        let luma = c[0] * 0.0722 + c[1] * 0.7152 + c[2] * 0.2126;
        c = c.map(|v| {
            let v = luma + (v - luma) * adj.saturation as f32;
            (0.5 + (v - 0.5) * adj.contrast as f32).clamp(0.0, 1.0)
        });
        if adj.invert {
            c = c.map(|v| 1.0 - v);
        }
        let p = c.map(|v| (v * a * 255.0 + 0.5) as u8);
        [p[0], p[1], p[2], s[3]]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::DrawFrame;
    use crate::transform::Transform;
    use std::sync::Arc;

    const RED: [u8; 4] = [0, 0, 255, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];

    fn layer(color: [u8; 4], t: Transform) -> LayerItems {
        let mut f = DrawFrame::image(Arc::new(Image::solid(64, 36, color)));
        f.transform(&t, 16.0 / 9.0);
        LayerItems { items: f.items, blend: t.blend, is_key: t.is_key }
    }

    fn px(img: &Image, x: usize, y: usize) -> [u8; 4] {
        img.data[(y * img.width + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn half_transparent_over_opaque() {
        let half = layer(RED, Transform { opacity: 0.5, ..Default::default() });
        let out = render(&[layer(BLUE, Transform::default()), half], 64, 36);
        assert_eq!(px(&out, 10, 10), [127, 0, 128, 255]);
    }

    #[test]
    fn fill_places_exact_pixels() {
        let t = Transform { fill: [0.25, 0.25, 0.5, 0.5], ..Default::default() };
        let out = render(&[layer(RED, t)], 64, 36);
        assert_eq!(px(&out, 15, 18), [0; 4]);
        assert_eq!(px(&out, 16, 9), RED);
        assert_eq!(px(&out, 47, 26), RED);
        assert_eq!(px(&out, 48, 18), [0; 4]);
        assert_eq!(px(&out, 20, 27), [0; 4]);
    }

    /// O caminho rápido tem de dar o mesmo resultado do caminho geral (forçado aqui por um clip que não corta nada).
    #[test]
    fn aligned_path_matches_general_path() {
        let mut img = Image::uninit(64, 36);
        for (i, p) in img.data.chunks_exact_mut(4).enumerate() {
            let a = [0, 255, 90, 200][(i / 20) % 4];
            p.copy_from_slice(&[(i * 7 % 256).min(a) as u8, (i * 3 % 256).min(a) as u8, (a / 2) as u8, a as u8]);
        }
        let img = Arc::new(img);
        for (x, y) in [(0.0, 0.0), (0.5, 0.0), (-0.25, 0.5), (0.125, -0.25), (1.0, 0.0), (-2.0, 3.0)] {
            for (opacity, additive) in [(1.0, false), (0.4, false), (0.7, true)] {
                let run = |general: bool| {
                    let mut f = DrawFrame::image(img.clone());
                    f.transform(&Transform { fill: [x, y, 1.0, 1.0], opacity, ..Default::default() }, 16.0 / 9.0);
                    f.items[0].additive = additive;
                    if general {
                        f.items[0].clips.push(crate::frame::Clip { space: Mat3::IDENTITY, rect: [0.0, 0.0, 1.0, 1.0] });
                    }
                    let layers = [layer(BLUE, Transform::default()), LayerItems { items: f.items, blend: Blend::Normal, is_key: false }];
                    render(&layers, 64, 36).data.clone()
                };
                assert!(run(false) == run(true), "fill {x} {y}, opacidade {opacity}, soma {additive}");
            }
        }
    }

    #[test]
    fn clip_and_crop() {
        let t = Transform { clip: [0.0, 0.0, 0.5, 1.0], crop: [0.25, 0.0, 1.0, 1.0], ..Default::default() };
        let out = render(&[layer(RED, t)], 64, 36);
        assert_eq!(px(&out, 15, 5), [0; 4]);
        assert_eq!(px(&out, 16, 5), RED);
        assert_eq!(px(&out, 31, 5), RED);
        assert_eq!(px(&out, 32, 5), [0; 4]);
    }

    #[test]
    fn key_layer_cuts_the_next_one() {
        let key = Transform { fill: [0.0, 0.0, 0.5, 1.0], is_key: true, ..Default::default() };
        let out = render(&[layer(BLUE, key), layer(RED, Transform::default())], 64, 36);
        assert_eq!(px(&out, 10, 10), RED);
        assert_eq!(px(&out, 40, 10), [0; 4]);
    }

    #[test]
    fn blend_and_color() {
        let mul = Transform { blend: Blend::Multiply, ..Default::default() };
        let out = render(&[layer(BLUE, Transform::default()), layer(RED, mul)], 64, 36);
        assert_eq!(px(&out, 1, 1), [0, 0, 0, 255]);
        let inv = Transform { color: ColorAdjust { invert: true, ..Default::default() }, ..Default::default() };
        assert_eq!(px(&render(&[layer(RED, inv)], 64, 36), 1, 1), [255, 255, 0, 255]);
    }

    #[test]
    fn mix_halves_add_up_to_opaque() {
        let mut items = Vec::new();
        for (c, o) in [(RED, 0.3), (RED, 0.7)] {
            let mut i = layer(c, Transform { opacity: o, ..Default::default() }).items.remove(0);
            i.additive = true;
            items.push(i);
        }
        let out = render(&[LayerItems { items, blend: Blend::Normal, is_key: false }], 64, 36);
        assert!(px(&out, 3, 3)[3] >= 254);
    }
}
