//! Transformações do MIXER.

use crate::compositor::Blend;
use crate::frame::ColorAdjust;
use crate::tween::Tween;

/// Matriz 3x3 aplicada a vetores coluna (x, y, 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat3(pub [[f64; 3]; 3]);

impl Mat3 {
    pub const IDENTITY: Mat3 = Mat3([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);

    pub fn translate(x: f64, y: f64) -> Mat3 {
        Mat3([[1.0, 0.0, x], [0.0, 1.0, y], [0.0, 0.0, 1.0]])
    }

    pub fn scale(x: f64, y: f64) -> Mat3 {
        Mat3([[x, 0.0, 0.0], [0.0, y, 0.0], [0.0, 0.0, 1.0]])
    }

    pub fn rotate(rad: f64) -> Mat3 {
        let (s, c) = rad.sin_cos();
        Mat3([[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]])
    }

    /// `self * other`: aplica `other` primeiro.
    pub fn mul(&self, other: &Mat3) -> Mat3 {
        let mut r = [[0.0; 3]; 3];
        for (y, row) in r.iter_mut().enumerate() {
            for (x, v) in row.iter_mut().enumerate() {
                *v = (0..3).map(|k| self.0[y][k] * other.0[k][x]).sum();
            }
        }
        Mat3(r)
    }

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let m = &self.0;
        let w = m[2][0] * x + m[2][1] * y + m[2][2];
        ((m[0][0] * x + m[0][1] * y + m[0][2]) / w, (m[1][0] * x + m[1][1] * y + m[1][2]) / w)
    }

    pub fn inverse(&self) -> Option<Mat3> {
        let m = &self.0;
        let cof = |a: usize, b: usize, c: usize, d: usize| m[a][b] * m[c][d] - m[a][d] * m[c][b];
        let det = m[0][0] * cof(1, 1, 2, 2) - m[0][1] * cof(1, 0, 2, 2) + m[0][2] * cof(1, 0, 2, 1);
        if det.abs() < 1e-12 {
            return None;
        }
        let r = [
            [cof(1, 1, 2, 2), -cof(0, 1, 2, 2), cof(0, 1, 1, 2)],
            [-cof(1, 0, 2, 2), cof(0, 0, 2, 2), -cof(0, 0, 1, 2)],
            [cof(1, 0, 2, 1), -cof(0, 0, 2, 1), cof(0, 0, 1, 1)],
        ];
        Some(Mat3(r.map(|row| row.map(|v| v / det))))
    }

    /// Homografia do quadrado unitário para os cantos [ul, ur, lr, ll].
    pub fn from_corners(c: &[f64; 8]) -> Mat3 {
        let [x0, y0, x1, y1, x2, y2, x3, y3] = *c;
        let (dx1, dx2, dx3) = (x1 - x2, x3 - x2, x0 - x1 + x2 - x3);
        let (dy1, dy2, dy3) = (y1 - y2, y3 - y2, y0 - y1 + y2 - y3);
        let det = dx1 * dy2 - dx2 * dy1;
        let (g, h) = if det.abs() < 1e-12 {
            (0.0, 0.0)
        } else {
            ((dx3 * dy2 - dx2 * dy3) / det, (dx1 * dy3 - dx3 * dy1) / det)
        };
        Mat3([
            [x1 - x0 + g * x1, x3 - x0 + h * x3, x0],
            [y1 - y0 + g * y1, y3 - y0 + h * y3, y0],
            [g, h, 1.0],
        ])
    }
}

pub const FULL_CORNERS: [f64; 8] = [0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0];

#[derive(Clone, Debug, PartialEq)]
pub struct Transform {
    pub opacity: f64,
    pub volume: f64,
    /// x, y, escala x, escala y
    pub fill: [f64; 4],
    pub clip: [f64; 4],
    /// esquerda, topo, direita, base
    pub crop: [f64; 4],
    pub anchor: [f64; 2],
    /// Radianos.
    pub angle: f64,
    pub perspective: [f64; 8],
    pub color: ColorAdjust,
    pub blend: Blend,
    pub is_key: bool,
}

impl Default for Transform {
    fn default() -> Self {
        Transform {
            opacity: 1.0,
            volume: 1.0,
            fill: [0.0, 0.0, 1.0, 1.0],
            clip: [0.0, 0.0, 1.0, 1.0],
            crop: [0.0, 0.0, 1.0, 1.0],
            anchor: [0.0, 0.0],
            angle: 0.0,
            perspective: FULL_CORNERS,
            color: ColorAdjust::default(),
            blend: Blend::Normal,
            is_key: false,
        }
    }
}

impl Transform {
    /// Mesma ordem do CasparCG: âncora, escala, rotação (corrigida pelo aspecto) e translação.
    pub fn matrix(&self, aspect: f64) -> Mat3 {
        let mut m = Mat3::translate(-self.anchor[0], -self.anchor[1]);
        if self.perspective != FULL_CORNERS {
            m = m.mul(&Mat3::from_corners(&self.perspective));
        }
        m = Mat3::scale(self.fill[2], self.fill[3]).mul(&m);
        if self.angle != 0.0 {
            m = Mat3::scale(1.0, 1.0 / aspect).mul(&m);
            m = Mat3::rotate(self.angle).mul(&m);
            m = Mat3::scale(1.0, aspect).mul(&m);
        }
        Mat3::translate(self.fill[0], self.fill[1]).mul(&m)
    }

    fn lerp(&self, to: &Transform, k: f64) -> Transform {
        let f = |a: f64, b: f64| if a == b { b } else { a + (b - a) * k };
        fn arr<const N: usize>(a: &[f64; N], b: &[f64; N], f: impl Fn(f64, f64) -> f64) -> [f64; N] {
            std::array::from_fn(|i| f(a[i], b[i]))
        }
        Transform {
            opacity: f(self.opacity, to.opacity),
            volume: f(self.volume, to.volume),
            fill: arr(&self.fill, &to.fill, f),
            clip: arr(&self.clip, &to.clip, f),
            crop: arr(&self.crop, &to.crop, f),
            anchor: arr(&self.anchor, &to.anchor, f),
            angle: f(self.angle, to.angle),
            perspective: arr(&self.perspective, &to.perspective, f),
            color: ColorAdjust {
                brightness: f(self.color.brightness, to.color.brightness),
                saturation: f(self.color.saturation, to.color.saturation),
                contrast: f(self.color.contrast, to.color.contrast),
                levels: arr(&self.color.levels, &to.color.levels, f),
                invert: to.color.invert,
            },
            blend: to.blend,
            is_key: to.is_key,
        }
    }
}

/// Transformação em animação entre dois estados.
#[derive(Clone, Default)]
pub struct Tweened {
    source: Transform,
    pub dest: Transform,
    duration: f64,
    time: f64,
    tween: Tween,
}

impl Tweened {
    pub fn fetch(&self) -> Transform {
        if self.time >= self.duration {
            return self.dest.clone();
        }
        self.source.lerp(&self.dest, self.tween.at(self.time, self.duration))
    }

    pub fn tick(&mut self, frames: f64) {
        self.time = (self.time + frames).min(self.duration);
    }

    pub fn retarget(&mut self, dest: Transform, duration: u32, tween: Tween) {
        *self = Tweened { source: self.fetch(), dest, duration: duration as f64, time: 0.0, tween };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f64, f64), b: (f64, f64)) {
        assert!((a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9, "{a:?} != {b:?}");
    }

    #[test]
    fn fill_and_anchor() {
        let t = Transform { fill: [0.5, 0.5, 0.5, 0.5], anchor: [0.5, 0.5], ..Default::default() };
        close(t.matrix(16.0 / 9.0).apply(0.0, 0.0), (0.25, 0.25));
        close(t.matrix(16.0 / 9.0).apply(1.0, 1.0), (0.75, 0.75));
    }

    #[test]
    fn perspective_maps_corners_and_inverts() {
        let c = [0.1, 0.0, 0.9, 0.1, 1.0, 0.8, 0.0, 1.0];
        let m = Mat3::from_corners(&c);
        for (i, (x, y)) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].into_iter().enumerate() {
            close(m.apply(x, y), (c[i * 2], c[i * 2 + 1]));
            close(m.inverse().unwrap().apply(c[i * 2], c[i * 2 + 1]), (x, y));
        }
    }

    #[test]
    fn retarget_midway_keeps_position() {
        let mut t = Tweened::default();
        t.retarget(Transform { opacity: 0.0, ..Default::default() }, 10, Tween::default());
        t.tick(5.0);
        assert_eq!(t.fetch().opacity, 0.5);
        t.retarget(Transform::default(), 10, Tween::default());
        assert_eq!(t.fetch().opacity, 0.5);
        t.tick(10.0);
        assert_eq!(t.fetch().opacity, 1.0);
    }
}
