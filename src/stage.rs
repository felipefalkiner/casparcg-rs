//! Camadas de um canal: o que está no ar, o que está em espera e as transformações do MIXER.

use crate::compositor::LayerItems;
use crate::format::Format;
use crate::frame::{DrawFrame, CHANNELS};
use crate::producer::{Producer, StillProducer};
use crate::state::State;
use crate::transform::{Transform, Tweened};
use crate::tween::Tween;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Layer {
    foreground: Option<Box<dyn Producer>>,
    background: Option<Box<dyn Producer>>,
    auto_play: bool,
    paused: bool,
}

impl Layer {
    fn load(&mut self, producer: Box<dyn Producer>, preview: bool, auto_play: bool) {
        self.background = Some(producer);
        self.auto_play = auto_play;
        if auto_play && self.foreground.is_none() {
            self.play();
        } else if preview {
            self.play();
            self.paused = true;
        }
    }

    fn preview(&mut self) {
        if self.background.is_some() {
            self.play();
            self.paused = true;
        }
    }

    fn play(&mut self) {
        if let Some(mut next) = self.background.take() {
            if let Some(mut current) = self.foreground.take() {
                next.set_leading(if self.paused {
                    Box::new(StillProducer::frozen(current.last_frame()))
                } else {
                    current
                });
            }
            self.foreground = Some(next);
            self.auto_play = false;
        }
        self.paused = false;
    }

    fn stop(&mut self) {
        self.foreground = None;
        self.auto_play = false;
    }

    fn receive(&mut self, samples: usize) -> DrawFrame {
        if let Some(next) = self.foreground.as_mut().and_then(|f| f.take_following()) {
            self.foreground = Some(next);
        }
        if self.auto_play {
            let delta = self.background.as_mut().and_then(|b| b.auto_play_delta());
            if let (Some(delta), Some(fg)) = (delta, &self.foreground) {
                let end = fg.frame_count().saturating_sub(delta);
                if fg.frame_number() + 1 >= end {
                    self.play();
                }
            }
        }
        let Some(fg) = self.foreground.as_mut() else { return DrawFrame::default() };
        let frame = if self.paused { None } else { fg.receive(samples) };
        frame.unwrap_or_else(|| fg.last_frame().without_audio())
    }
}

pub struct Stage {
    pub format: Format,
    layers: BTreeMap<i32, Layer>,
    transforms: BTreeMap<i32, Tweened>,
    volumes: BTreeMap<i32, f64>,
    deferred: Vec<Change>,
    pub master_volume: f64,
}

/// Uma mudança do MIXER, aplicada na hora ou guardada até o `MIXER COMMIT`.
pub struct Change {
    pub layer: i32,
    pub apply: Box<dyn Fn(&mut Transform) + Send>,
    pub duration: u32,
    pub tween: Tween,
}

pub struct Tick {
    pub layers: Vec<LayerItems>,
    pub audio: Vec<f32>,
}

impl Stage {
    pub fn new(format: Format) -> Stage {
        Stage {
            format,
            layers: BTreeMap::new(),
            transforms: BTreeMap::new(),
            volumes: BTreeMap::new(),
            deferred: Vec::new(),
            master_volume: 1.0,
        }
    }

    pub fn aspect(&self) -> f64 {
        self.format.width as f64 / self.format.height as f64
    }

    fn layer(&mut self, index: i32) -> &mut Layer {
        self.layers.entry(index).or_default()
    }

    pub fn load(&mut self, index: i32, producer: Box<dyn Producer>, preview: bool, auto_play: bool) {
        self.layer(index).load(producer, preview, auto_play);
    }
    pub fn preview(&mut self, index: i32) {
        self.layer(index).preview();
    }
    pub fn play(&mut self, index: i32) {
        self.layer(index).play();
    }
    pub fn pause(&mut self, index: i32) {
        self.layer(index).paused = true;
    }
    pub fn resume(&mut self, index: i32) {
        self.layer(index).paused = false;
    }
    pub fn stop(&mut self, index: i32) {
        self.layer(index).stop();
    }
    pub fn clear(&mut self, index: Option<i32>) {
        match index {
            Some(i) => drop(self.layers.remove(&i)),
            None => self.layers.clear(),
        }
    }

    pub fn foreground(&mut self, index: i32) -> Option<&mut Box<dyn Producer>> {
        self.layers.get_mut(&index)?.foreground.as_mut()
    }
    pub fn background(&mut self, index: i32) -> Option<&mut Box<dyn Producer>> {
        self.layers.get_mut(&index)?.background.as_mut()
    }

    pub fn take_layer(&mut self, index: i32) -> (Option<Layer>, Option<Tweened>) {
        (self.layers.remove(&index), self.transforms.remove(&index))
    }
    pub fn put_layer(&mut self, index: i32, layer: Option<Layer>) {
        if let Some(l) = layer {
            self.layers.insert(index, l);
        }
    }
    pub fn put_transform(&mut self, index: i32, t: Option<Tweened>) {
        if let Some(t) = t {
            self.transforms.insert(index, t);
        }
    }

    /// Troca todas as camadas com outro canal.
    pub fn swap_all(&mut self, other: &mut Stage, transforms: bool) {
        std::mem::swap(&mut self.layers, &mut other.layers);
        if transforms {
            std::mem::swap(&mut self.transforms, &mut other.transforms);
        }
    }

    /// Valor atual, que é o que o MIXER responde quando consultado.
    pub fn transform(&self, index: i32) -> Transform {
        self.transforms.get(&index).map(|t| t.fetch()).unwrap_or_default()
    }

    pub fn change(&mut self, changes: Vec<Change>, defer: bool) {
        if defer {
            self.deferred.extend(changes);
            return;
        }
        for c in changes {
            let t = self.transforms.entry(c.layer).or_default();
            let mut dest = t.dest.clone();
            (c.apply)(&mut dest);
            t.retarget(dest, c.duration, c.tween);
        }
    }

    pub fn commit(&mut self) {
        let changes = std::mem::take(&mut self.deferred);
        self.change(changes, false);
    }

    pub fn clear_transforms(&mut self, index: Option<i32>) {
        match index {
            Some(i) => drop(self.transforms.remove(&i)),
            None => self.transforms.clear(),
        }
    }

    /// Avança um quadro.
    pub fn tick(&mut self, samples: usize) -> Tick {
        let step = 1.0 / self.format.fields as f64;
        self.transforms.values_mut().for_each(|t| t.tick(step));
        let aspect = self.aspect();
        let mut out = Tick { layers: Vec::new(), audio: vec![0.0; samples * CHANNELS] };
        for (index, layer) in &mut self.layers {
            let t = self.transforms.get(index).map(|t| t.fetch()).unwrap_or_default();
            let mut frame = layer.receive(samples);
            let previous = self.volumes.insert(*index, t.volume).unwrap_or(t.volume);
            frame.ramp_volume(previous, t.volume);
            out.audio.iter_mut().zip(&frame.audio).for_each(|(a, b)| *a += b);
            frame.transform(&t, aspect);
            if !frame.items.is_empty() {
                out.layers.push(LayerItems { items: frame.items, blend: t.blend, is_key: t.is_key });
            }
        }
        let master = self.master_volume as f32;
        out.audio.iter_mut().for_each(|s| *s = (*s * master).clamp(-1.0, 1.0));
        out
    }

    pub fn state(&self) -> State {
        let mut out = State::default();
        for (index, layer) in &self.layers {
            let mut s = State::default();
            for (side, p) in [("foreground", &layer.foreground), ("background", &layer.background)] {
                let mut inner = State::default();
                if let Some(p) = p {
                    p.state(&mut inner);
                }
                inner.push("producer", p.as_ref().map_or("empty", |p| p.name()));
                if side == "foreground" {
                    inner.push("paused", layer.paused);
                }
                s.extend(side, inner);
            }
            out.extend(&format!("stage/layer/{index}"), s);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transition::{TransitionInfo, TransitionProducer};

    /// Clipe de tamanho fixo que anota o próprio número na opacidade.
    struct Clip {
        len: u64,
        pos: u64,
    }
    impl Producer for Clip {
        fn name(&self) -> &'static str {
            "clip"
        }
        fn receive(&mut self, samples: usize) -> Option<DrawFrame> {
            (self.pos < self.len).then(|| {
                self.pos += 1;
                DrawFrame { items: Vec::new(), audio: vec![1.0; samples * CHANNELS] }
            })
        }
        fn last_frame(&mut self) -> DrawFrame {
            DrawFrame::default()
        }
        fn frame_number(&self) -> u64 {
            self.pos.saturating_sub(1)
        }
        fn frame_count(&self) -> u64 {
            self.len
        }
    }

    fn stage() -> Stage {
        Stage::new(Format::parse("720p5000").unwrap())
    }

    fn cut(p: Box<dyn Producer>) -> Box<dyn Producer> {
        Box::new(TransitionProducer::new(p, TransitionInfo::default(), 1.0))
    }

    #[test]
    fn auto_starts_right_after_the_clip_ends() {
        let mut s = stage();
        s.load(1, cut(Box::new(Clip { len: 3, pos: 0 })), false, false);
        s.play(1);
        s.load(1, cut(Box::new(StillProducer::color("RED").unwrap())), false, true);
        let shown: Vec<bool> = (0..5).map(|_| !s.tick(960).layers.is_empty()).collect();
        assert_eq!(shown, [false, false, false, true, true]);
    }

    #[test]
    fn load_shows_paused_and_clear_empties() {
        let mut s = stage();
        s.load(1, cut(Box::new(StillProducer::color("RED").unwrap())), true, false);
        assert!(s.layers[&1].paused);
        s.play(1);
        assert!(!s.layers[&1].paused);
        assert_eq!(s.tick(960).layers.len(), 1);
        s.clear(None);
        assert!(s.tick(960).layers.is_empty());
    }

    #[test]
    fn deferred_changes_wait_for_commit() {
        let mut s = stage();
        let half = || Change {
            layer: 1,
            apply: Box::new(|t: &mut Transform| t.opacity = 0.5),
            duration: 0,
            tween: Tween::default(),
        };
        s.change(vec![half()], true);
        assert_eq!(s.transform(1).opacity, 1.0);
        s.commit();
        assert_eq!(s.transform(1).opacity, 0.5);
    }

    #[test]
    fn volume_is_applied_and_ramped() {
        let mut s = stage();
        s.load(1, Box::new(Clip { len: 99, pos: 0 }), false, false);
        s.play(1);
        assert_eq!(s.tick(960).audio[0], 1.0);
        let mute = Change {
            layer: 1,
            apply: Box::new(|t: &mut Transform| t.volume = 0.0),
            duration: 0,
            tween: Tween::default(),
        };
        s.change(vec![mute], false);
        let a = s.tick(960).audio;
        assert!(a[0] > 0.99 && a[1919] == 0.0);
    }
}
