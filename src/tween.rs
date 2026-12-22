//! Curvas de animação com os nomes do CasparCG (`LINEAR`, `EASEINOUTQUAD`, ...).

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Curve {
    Linear,
    Quad,
    Cubic,
    Quart,
    Quint,
    Sine,
    Expo,
    Circ,
    Elastic,
    Back,
    Bounce,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ease {
    In,
    Out,
    InOut,
    OutIn,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tween {
    curve: Curve,
    ease: Ease,
}

impl Default for Tween {
    fn default() -> Self {
        Tween { curve: Curve::Linear, ease: Ease::In }
    }
}

impl Tween {
    pub fn parse(name: &str) -> Option<Tween> {
        let lower = name.to_lowercase();
        // Parâmetros opcionais ("easeoutelastic:0.5") são aceitos, mas usam os valores padrão.
        let base = lower.split(':').next().unwrap_or("");
        if base.is_empty() || base == "linear" || base == "easenone" {
            return Some(Tween::default());
        }
        let rest = base.strip_prefix("ease")?;
        let (ease, curve) = [("inout", Ease::InOut), ("outin", Ease::OutIn), ("in", Ease::In), ("out", Ease::Out)]
            .into_iter()
            .find_map(|(p, e)| rest.strip_prefix(p).map(|c| (e, c)))?;
        let curve = match curve {
            "quad" => Curve::Quad,
            "cubic" => Curve::Cubic,
            "quart" => Curve::Quart,
            "quint" => Curve::Quint,
            "sine" => Curve::Sine,
            "expo" => Curve::Expo,
            "circ" => Curve::Circ,
            "elastic" => Curve::Elastic,
            "back" => Curve::Back,
            "bounce" => Curve::Bounce,
            _ => return None,
        };
        Some(Tween { curve, ease })
    }

    /// Progresso (0 a 1, podendo ultrapassar em back/elastic) no quadro `t` de `duration`.
    pub fn at(&self, t: f64, duration: f64) -> f64 {
        if duration <= 0.0 || t >= duration {
            return 1.0;
        }
        if t <= 0.0 {
            return 0.0;
        }
        let x = t / duration;
        let ease_in = |x: f64| self.ease_in(x);
        let ease_out = |x: f64| 1.0 - self.ease_in(1.0 - x);
        match self.ease {
            Ease::In => ease_in(x),
            Ease::Out => ease_out(x),
            Ease::InOut if x < 0.5 => ease_in(x * 2.0) / 2.0,
            Ease::InOut => 0.5 + ease_out(x * 2.0 - 1.0) / 2.0,
            Ease::OutIn if x < 0.5 => ease_out(x * 2.0) / 2.0,
            Ease::OutIn => 0.5 + ease_in(x * 2.0 - 1.0) / 2.0,
        }
    }

    fn ease_in(&self, x: f64) -> f64 {
        let in_out = self.ease == Ease::InOut;
        match self.curve {
            Curve::Linear => x,
            Curve::Quad => x * x,
            Curve::Cubic => x.powi(3),
            Curve::Quart => x.powi(4),
            Curve::Quint => x.powi(5),
            Curve::Sine => 1.0 - (x * PI / 2.0).cos(),
            Curve::Expo if x <= 0.0 => 0.0,
            Curve::Expo => 2f64.powf(10.0 * (x - 1.0)),
            Curve::Circ => 1.0 - (1.0 - x * x).max(0.0).sqrt(),
            Curve::Elastic if x <= 0.0 || x >= 1.0 => x.clamp(0.0, 1.0),
            Curve::Elastic => {
                let p = if in_out { 0.45 } else { 0.3 };
                let t = x - 1.0;
                -(2f64.powf(10.0 * t) * ((t - p / 4.0) * 2.0 * PI / p).sin())
            }
            Curve::Back => {
                let s = if in_out { 1.70158 * 1.525 } else { 1.70158 };
                x * x * ((s + 1.0) * x - s)
            }
            Curve::Bounce => 1.0 - bounce_out(1.0 - x),
        }
    }
}

fn bounce_out(x: f64) -> f64 {
    const N: f64 = 7.5625;
    if x < 1.0 / 2.75 {
        N * x * x
    } else if x < 2.0 / 2.75 {
        N * (x - 1.5 / 2.75).powi(2) + 0.75
    } else if x < 2.5 / 2.75 {
        N * (x - 2.25 / 2.75).powi(2) + 0.9375
    } else {
        N * (x - 2.625 / 2.75).powi(2) + 0.984375
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_curves_hit_both_ends() {
        for ease in ["in", "out", "inout", "outin"] {
            for curve in ["quad", "cubic", "quart", "quint", "sine", "expo", "circ", "elastic", "back", "bounce"] {
                let t = Tween::parse(&format!("EASE{ease}{curve}")).unwrap();
                assert_eq!(t.at(0.0, 25.0), 0.0);
                assert_eq!(t.at(25.0, 25.0), 1.0);
                assert!((t.at(0.01, 25.0)).abs() < 0.05, "{ease}{curve}");
                assert!((t.at(24.99, 25.0) - 1.0).abs() < 0.05, "{ease}{curve}");
            }
        }
    }

    #[test]
    fn known_values() {
        assert_eq!(Tween::parse("linear").unwrap().at(5.0, 10.0), 0.5);
        assert_eq!(Tween::parse("easeinquad").unwrap().at(5.0, 10.0), 0.25);
        assert_eq!(Tween::parse("easeoutquad").unwrap().at(5.0, 10.0), 0.75);
        assert_eq!(Tween::default().at(0.0, 0.0), 1.0);
        assert!(Tween::parse("easewhatever").is_none());
    }
}
