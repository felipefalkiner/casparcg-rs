//! Transições entre o que está no ar e o próximo producer.

use crate::amcp::AmcpError;
use crate::frame::DrawFrame;
use crate::producer::Producer;
use crate::state::State;
use crate::transform::Transform;
use crate::tween::Tween;
use anyhow::Result;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Cut,
    Mix,
    Push,
    Slide,
    Wipe,
    FadeCut,
    CutFade,
    VFade,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Direction {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransitionInfo {
    pub kind: Kind,
    pub duration: u64,
    pub tween: Tween,
    /// De onde a nova imagem entra.
    pub from: Direction,
}

impl Default for TransitionInfo {
    fn default() -> Self {
        TransitionInfo { kind: Kind::Cut, duration: 0, tween: Tween::default(), from: Direction::Left }
    }
}

impl TransitionInfo {
    /// `<tipo> <duração> [tween] [direção]` em qualquer posição dos parâmetros.
    pub fn from_params(params: &[String]) -> TransitionInfo {
        let upper: Vec<String> = params.iter().map(|p| p.to_uppercase()).collect();
        let found = upper.windows(2).enumerate().skip(1).rev().find_map(|(i, w)| {
            let kind = match w[0].as_str() {
                "CUT" => Kind::Cut,
                "MIX" => Kind::Mix,
                "PUSH" => Kind::Push,
                "SLIDE" => Kind::Slide,
                "WIPE" => Kind::Wipe,
                "FADECUT" => Kind::FadeCut,
                "CUTFADE" => Kind::CutFade,
                "VFADE" => Kind::VFade,
                _ => return None,
            };
            Some((i, kind, w[1].parse::<u64>().ok()?))
        });
        let Some((i, kind, duration)) = found else { return TransitionInfo::default() };
        if duration == 0 {
            return TransitionInfo::default();
        }
        let mut info = TransitionInfo { kind, duration, ..Default::default() };
        let mut rest = upper[i + 2..].iter().peekable();
        if let Some(t) = rest.peek().filter(|t| t.starts_with("EASE") || t.as_str() == "LINEAR") {
            info.tween = Tween::parse(t).unwrap_or_default();
            rest.next();
        }
        info.from = match rest.next().map(String::as_str) {
            Some("FROMRIGHT" | "LEFT") => Direction::Right,
            Some("FROMTOP" | "DOWN") => Direction::Top,
            Some("FROMBOTTOM" | "UP") => Direction::Bottom,
            _ => Direction::Left,
        };
        info
    }
}

pub struct TransitionProducer {
    info: TransitionInfo,
    aspect: f64,
    current: u64,
    src: Option<Box<dyn Producer>>,
    /// Só fica vazio depois de `take_following`.
    dst: Option<Box<dyn Producer>>,
    volumes: (f64, f64),
}

impl TransitionProducer {
    pub fn new(dst: Box<dyn Producer>, info: TransitionInfo, aspect: f64) -> TransitionProducer {
        TransitionProducer { info, aspect, current: 0, src: None, dst: Some(dst), volumes: (1.0, 0.0) }
    }

    fn compose(&self, mut src: DrawFrame, mut dst: DrawFrame) -> DrawFrame {
        let last = self.info.duration.saturating_sub(1) as f64;
        let delta = self.info.tween.at(self.current as f64, last);
        let linear = if last <= 0.0 { 1.0 } else { self.current as f64 / last };
        let opacity = |f: &mut DrawFrame, o: f64| f.items.iter_mut().for_each(|i| i.opacity *= o);
        let shift = |f: &mut DrawFrame, amount: f64| {
            let (x, y) = match self.info.from {
                Direction::Left => (amount, 0.0),
                Direction::Right => (-amount, 0.0),
                Direction::Top => (0.0, amount),
                Direction::Bottom => (0.0, -amount),
            };
            f.transform(&Transform { fill: [x, y, 1.0, 1.0], ..Default::default() }, self.aspect);
        };
        match self.info.kind {
            Kind::Cut => return src,
            Kind::FadeCut => {
                opacity(&mut src, 1.0 - delta);
                return src;
            }
            Kind::CutFade => {
                opacity(&mut dst, linear);
                return dst;
            }
            Kind::VFade => {
                let (mut f, o) =
                    if delta < 0.5 { (src, 1.0 - delta * 2.0) } else { (dst, (delta - 0.5) * 2.0) };
                opacity(&mut f, o);
                return f;
            }
            Kind::Mix => {
                opacity(&mut src, 1.0 - delta);
                opacity(&mut dst, delta);
                src.items.iter_mut().chain(&mut dst.items).for_each(|i| i.additive = true);
            }
            Kind::Slide => shift(&mut dst, delta - 1.0),
            Kind::Push => {
                shift(&mut dst, delta - 1.0);
                shift(&mut src, delta);
            }
            Kind::Wipe => {
                // Como no original, LEFT/TOP revelam a partir da borda oposta à do SLIDE.
                let clip = match self.info.from {
                    Direction::Right => [0.0, 0.0, delta, 1.0],
                    Direction::Left => [1.0 - delta, 0.0, 1.0, 1.0],
                    Direction::Bottom => [0.0, 0.0, 1.0, delta],
                    Direction::Top => [0.0, 1.0 - delta, 1.0, 1.0],
                };
                if delta <= 0.0 {
                    dst.items.clear();
                }
                dst.transform(&Transform { clip, ..Default::default() }, self.aspect);
            }
        }
        src.items.append(&mut dst.items);
        src
    }

    /// Volumes de saída e entrada no fim do quadro atual.
    fn target_volumes(&self) -> (f64, f64) {
        let last = self.info.duration.saturating_sub(1) as f64;
        let delta = self.info.tween.at(self.current as f64, last).clamp(0.0, 1.0);
        match self.info.kind {
            Kind::Cut => (1.0, 0.0),
            Kind::FadeCut => (1.0 - delta, 0.0),
            Kind::CutFade => (0.0, if last <= 0.0 { 1.0 } else { self.current as f64 / last }),
            Kind::VFade => ((1.0 - delta * 2.0).max(0.0), ((delta - 0.5) * 2.0).max(0.0)),
            _ => (1.0 - delta, delta),
        }
    }
}

fn pull(p: &mut dyn Producer, samples: usize) -> DrawFrame {
    p.receive(samples).unwrap_or_else(|| p.last_frame().without_audio())
}

impl Producer for TransitionProducer {
    fn name(&self) -> &'static str {
        self.dst.as_ref().map_or("empty", |d| d.name())
    }

    fn receive(&mut self, samples: usize) -> Option<DrawFrame> {
        let dst = self.dst.as_mut()?;
        // Enquanto o novo não tem imagem, o anterior continua no ar.
        if !dst.is_ready() {
            return self.src.as_mut().map(|s| pull(s.as_mut(), samples)).or(Some(DrawFrame::default()));
        }
        if self.current >= self.info.duration {
            return dst.receive(samples);
        }
        let uses_src = self.info.kind != Kind::CutFade;
        let halfway = self.info.tween.at(self.current as f64, self.info.duration.saturating_sub(1) as f64) >= 0.5;
        let uses_dst = match self.info.kind {
            Kind::Cut | Kind::FadeCut => false,
            Kind::VFade => halfway,
            _ => true,
        };
        let mut src = match self.src.as_mut() {
            Some(s) if uses_src => pull(s.as_mut(), samples),
            _ => DrawFrame::default(),
        };
        let mut new = if uses_dst { pull(dst.as_mut(), samples) } else { DrawFrame::default() };
        let volumes = self.target_volumes();
        src.ramp_volume(self.volumes.0, volumes.0);
        new.ramp_volume(self.volumes.1, volumes.1);
        self.volumes = volumes;
        src.mix_audio(&new.audio);
        let audio = std::mem::take(&mut src.audio);
        let mut out = self.compose(src, new);
        out.audio = audio;
        self.current += 1;
        Some(out)
    }

    fn last_frame(&mut self) -> DrawFrame {
        let ready = self.dst.as_mut().is_some_and(|d| d.is_ready());
        let done = ready && self.current >= self.info.duration;
        let p = if done { self.dst.as_mut() } else { self.src.as_mut() };
        p.map(|p| p.last_frame()).unwrap_or_default()
    }

    fn is_ready(&mut self) -> bool {
        self.dst.as_mut().is_some_and(|d| d.is_ready())
    }

    fn call(&mut self, params: &[String]) -> Result<String, AmcpError> {
        self.dst.as_mut().ok_or(AmcpError::BadParameter)?.call(params)
    }

    fn frame_number(&self) -> u64 {
        self.dst.as_ref().map_or(0, |d| d.frame_number())
    }

    fn frame_count(&self) -> u64 {
        self.dst.as_ref().map_or(0, |d| d.frame_count())
    }

    fn set_leading(&mut self, leading: Box<dyn Producer>) {
        self.src = Some(leading);
    }

    fn take_following(&mut self) -> Option<Box<dyn Producer>> {
        if self.current >= self.info.duration && self.is_ready() {
            return self.dst.take();
        }
        None
    }

    fn auto_play_delta(&mut self) -> Option<u64> {
        if !self.is_ready() {
            return None;
        }
        Some(match self.info.kind {
            Kind::CutFade => 1,
            Kind::VFade => self.info.duration / 2,
            _ => self.info.duration,
        })
    }

    fn state(&self, out: &mut State) {
        if let Some(d) = &self.dst {
            d.state(out);
        }
        out.push("transition/type", format!("{:?}", self.info.kind).to_lowercase());
        out.push("transition/frame", vec![self.current as i64, self.info.duration as i64]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::producer::StillProducer;

    fn parse(s: &str) -> TransitionInfo {
        TransitionInfo::from_params(&s.split(' ').map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn parses_parameters() {
        let t = parse("AMB LOOP mix 25 easeinsine right");
        assert_eq!((t.kind, t.duration, t.from), (Kind::Mix, 25, Direction::Left));
        assert_eq!(t.tween, Tween::parse("easeinsine").unwrap());
        assert_eq!(parse("AMB PUSH 10 LEFT").from, Direction::Right);
        assert_eq!(parse("AMB"), TransitionInfo::default());
        assert_eq!(parse("AMB MIX 0"), TransitionInfo::default());
        // Um clipe chamado "MIX" não é uma transição.
        assert_eq!(parse("MIX 25"), TransitionInfo::default());
    }

    #[test]
    fn runs_for_its_duration_then_hands_over() {
        let color = |c| Box::new(StillProducer::color(c).unwrap());
        let mut t = TransitionProducer::new(color("RED"), parse("RED MIX 3"), 1.0);
        t.set_leading(color("BLUE"));
        let opacities: Vec<_> = (0..3)
            .map(|_| t.receive(960).unwrap().items.iter().map(|i| i.opacity).collect::<Vec<_>>())
            .collect();
        assert_eq!(opacities, [[1.0, 0.0], [0.5, 0.5], [0.0, 1.0]]);
        assert!(t.take_following().is_some());
    }
}
