//! Imagens BGRA pré-multiplicadas e a descrição do que desenhar em cada quadro.

use crate::transform::{Mat3, Transform};
use std::sync::{Arc, Mutex};

pub const CHANNELS: usize = 2;

/// Buffers reaproveitados: alocar 8 MB por quadro custa mais que preenchê-los.
static POOL: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
const POOL_LIMIT: usize = 48;
const POOL_BYTES: usize = 512 << 20;

/// BGRA de 8 bits com alpha pré-multiplicado.
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
    pub opaque: bool,
}

impl Image {
    /// O conteúdo é indefinido (pode ser de um quadro antigo): quem chama preenche tudo.
    pub fn uninit(width: usize, height: usize) -> Image {
        let len = width * height * 4;
        let mut pool = POOL.lock().unwrap();
        let found = pool.iter().position(|b| b.len() == len);
        let data = found.map(|i| pool.swap_remove(i));
        drop(pool);
        Image { width, height, data: data.unwrap_or_else(|| vec![0; len]), opaque: false }
    }

    pub fn solid(width: usize, height: usize, bgra: [u8; 4]) -> Image {
        let mut img = Image::uninit(width, height);
        img.data.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&bgra));
        img.opaque = bgra[3] == 255;
        img
    }

    pub fn premultiply(&mut self) {
        for p in self.data.chunks_exact_mut(4) {
            let a = p[3] as u32;
            if a != 255 {
                for c in &mut p[..3] {
                    *c = mul255(*c as u32, a) as u8;
                }
            }
        }
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        // Imagens pequenas não compensam ocupar o pool.
        if self.data.len() < 1 << 16 {
            return;
        }
        if let Ok(mut pool) = POOL.lock() {
            let mut bytes = pool.iter().map(Vec::len).sum::<usize>() + self.data.len();
            while pool.len() >= POOL_LIMIT || (bytes > POOL_BYTES && !pool.is_empty()) {
                bytes -= pool.remove(0).len();
            }
            pool.push(std::mem::take(&mut self.data));
        }
    }
}

#[inline(always)]
pub fn mul255(a: u32, b: u32) -> u32 {
    let t = a * b + 128;
    (t + (t >> 8)) >> 8
}

/// Região (em coordenadas de `space`) fora da qual o item não aparece.
#[derive(Clone, PartialEq)]
pub struct Clip {
    /// Leva o espaço da região até a tela.
    pub space: Mat3,
    pub rect: [f64; 4],
}

/// Uma imagem posicionada. A matriz leva o quadrado unitário da imagem até o da tela.
#[derive(Clone)]
pub struct Item {
    pub image: Arc<Image>,
    pub matrix: Mat3,
    pub clips: Vec<Clip>,
    pub color: ColorAdjust,
    pub opacity: f64,
    /// Soma em vez de sobrepor (lados de uma transição MIX).
    pub additive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorAdjust {
    pub brightness: f64,
    pub saturation: f64,
    pub contrast: f64,
    /// entrada mín., entrada máx., gama, saída mín., saída máx.
    pub levels: [f64; 5],
    pub invert: bool,
}

impl Default for ColorAdjust {
    fn default() -> Self {
        ColorAdjust { brightness: 1.0, saturation: 1.0, contrast: 1.0, levels: [0.0, 1.0, 1.0, 0.0, 1.0], invert: false }
    }
}

/// Resultado de um producer: itens a desenhar e áudio estéreo intercalado.
#[derive(Clone, Default)]
pub struct DrawFrame {
    pub items: Vec<Item>,
    pub audio: Vec<f32>,
}

impl DrawFrame {
    pub fn image(image: Arc<Image>) -> DrawFrame {
        DrawFrame { items: vec![Item::new(image)], audio: Vec::new() }
    }

    pub fn without_audio(mut self) -> DrawFrame {
        self.audio.clear();
        self
    }

    /// Aplica volume variando linearmente ao longo do quadro, para não estalar.
    pub fn ramp_volume(&mut self, from: f64, to: f64) {
        if from == 1.0 && to == 1.0 {
            return;
        }
        let frames = (self.audio.len() / CHANNELS).max(1) as f64;
        for (i, s) in self.audio.chunks_exact_mut(CHANNELS).enumerate() {
            let v = (from + (to - from) * (i as f64 + 1.0) / frames) as f32;
            s.iter_mut().for_each(|s| *s *= v);
        }
    }

    pub fn mix_audio(&mut self, other: &[f32]) {
        if self.audio.len() < other.len() {
            self.audio.resize(other.len(), 0.0);
        }
        self.audio.iter_mut().zip(other).for_each(|(a, b)| *a += b);
    }

    /// Coloca tudo que está neste quadro dentro de `t`.
    pub fn transform(&mut self, t: &Transform, aspect: f64) {
        if *t == Transform::default() {
            return;
        }
        let m = t.matrix(aspect);
        for item in &mut self.items {
            item.matrix = m.mul(&item.matrix);
            for c in &mut item.clips {
                c.space = m.mul(&c.space);
            }
            if t.crop != [0.0, 0.0, 1.0, 1.0] {
                item.clips.push(Clip { space: m, rect: t.crop });
            }
            if t.clip != [0.0, 0.0, 1.0, 1.0] {
                let [x, y, w, h] = t.clip;
                item.clips.push(Clip { space: Mat3::IDENTITY, rect: [x, y, x + w, y + h] });
            }
            item.opacity *= t.opacity;
            let (a, b) = (&mut item.color, &t.color);
            a.brightness *= b.brightness;
            a.saturation *= b.saturation;
            a.contrast *= b.contrast;
            a.invert |= b.invert;
            a.levels = [
                a.levels[0].max(b.levels[0]),
                a.levels[1].min(b.levels[1]),
                a.levels[2] * b.levels[2],
                a.levels[3].max(b.levels[3]),
                a.levels[4].min(b.levels[4]),
            ];
        }
    }
}

/// Mesma imagem (o mesmo buffer) desenhada do mesmo jeito.
impl PartialEq for Item {
    fn eq(&self, o: &Item) -> bool {
        Arc::ptr_eq(&self.image, &o.image)
            && self.matrix == o.matrix
            && self.clips == o.clips
            && self.color == o.color
            && self.opacity == o.opacity
            && self.additive == o.additive
    }
}

impl Item {
    pub fn new(image: Arc<Image>) -> Item {
        Item {
            image,
            matrix: Mat3::IDENTITY,
            clips: Vec::new(),
            color: ColorAdjust::default(),
            opacity: 1.0,
            additive: false,
        }
    }
}
