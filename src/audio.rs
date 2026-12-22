//! Saída para o dispositivo de áudio do sistema.

use crate::channel::{Consumer, Output};
use crate::frame::CHANNELS;
use crate::SAMPLE_RATE;
use anyhow::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use crossbeam_channel::{bounded, Sender};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Margem contra variações do agendador, em amostras por canal (60 ms).
const TARGET: usize = SAMPLE_RATE as usize * 60 / 1000;

#[derive(Default)]
struct Ring {
    samples: VecDeque<f32>,
    playing: bool,
    /// Posição fracionária entre duas amostras, quando o dispositivo não usa 48 kHz.
    phase: f64,
}

impl Ring {
    fn push(&mut self, audio: &[f32]) {
        self.samples.extend(audio);
        // Os relógios do canal e do dispositivo divergem aos poucos: descarta o excesso.
        let len = self.samples.len() / CHANNELS;
        if len > TARGET * 4 {
            self.samples.drain(..(len - TARGET) * CHANNELS);
        }
    }

    /// Próxima amostra, avançando `step` amostras de 48 kHz.
    fn next(&mut self, step: f64) -> [f32; CHANNELS] {
        let frames = self.samples.len() / CHANNELS;
        if !self.playing {
            if frames < TARGET {
                return [0.0; CHANNELS];
            }
            self.playing = true;
        }
        if frames < 3 {
            self.playing = false;
            return [0.0; CHANNELS];
        }
        let k = self.phase as f32;
        let out = std::array::from_fn(|c| self.samples[c] * (1.0 - k) + self.samples[CHANNELS + c] * k);
        self.phase += step;
        let whole = self.phase as usize;
        self.phase -= whole as f64;
        self.samples.drain(..whole.min(frames - 1) * CHANNELS);
        out
    }
}

pub struct AudioConsumer {
    ring: Arc<Mutex<Ring>>,
    /// Solta a thread que mantém o stream aberto.
    _stop: Sender<()>,
}

impl AudioConsumer {
    pub fn new(device: Option<&str>) -> Result<AudioConsumer> {
        let ring = Arc::new(Mutex::new(Ring::default()));
        let (stop, stopped) = bounded::<()>(0);
        let (ready, result) = bounded(1);
        let (r, device) = (ring.clone(), device.map(str::to_string));
        // O stream do cpal precisa viver na thread que o criou.
        std::thread::spawn(move || match open(device.as_deref(), r) {
            Ok(stream) => {
                let _ = ready.send(Ok(()));
                let _ = stopped.recv();
                drop(stream);
            }
            Err(e) => drop(ready.send(Err(e))),
        });
        result.recv().context("a thread de áudio terminou")??;
        Ok(AudioConsumer { ring, _stop: stop })
    }
}

fn open(name: Option<&str>, ring: Arc<Mutex<Ring>>) -> Result<cpal::Stream> {
    let host = cpal::default_host();
    let device = match name {
        None => host.default_output_device().context("nenhum dispositivo de saída de áudio")?,
        Some(name) => {
            let label = |d: &cpal::Device| d.description().map(|d| d.name().to_string()).unwrap_or_default();
            let devices: Vec<_> = host.output_devices()?.collect();
            let names: Vec<String> = devices.iter().map(label).collect();
            let i = names.iter().position(|n| n.to_lowercase().contains(&name.to_lowercase()));
            let i = i.with_context(|| format!("dispositivo \"{name}\" não encontrado; há: {}", names.join(", ")))?;
            devices.into_iter().nth(i).unwrap()
        }
    };
    let config = device.default_output_config()?;
    let format = config.sample_format();
    let config: StreamConfig = config.into();
    crate::log!("áudio: {} Hz, {} canais", config.sample_rate, config.channels);
    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, config, ring),
        SampleFormat::I16 => build::<i16>(&device, config, ring),
        SampleFormat::I32 => build::<i32>(&device, config, ring),
        other => bail!("formato de áudio não suportado: {other}"),
    }?;
    stream.play()?;
    Ok(stream)
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    ring: Arc<Mutex<Ring>>,
) -> Result<cpal::Stream> {
    let channels = config.channels as usize;
    let step = SAMPLE_RATE as f64 / config.sample_rate as f64;
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let mut ring = ring.lock().unwrap();
            for out in data.chunks_mut(channels) {
                let s = ring.next(step);
                for (c, v) in out.iter_mut().enumerate() {
                    let sample = match (channels, s.get(c)) {
                        (1, _) => (s[0] + s[1]) / 2.0,
                        (_, Some(s)) => *s,
                        _ => 0.0,
                    };
                    *v = T::from_sample(sample);
                }
            }
        },
        |e| crate::log!("áudio: {e}"),
        None,
    )?;
    Ok(stream)
}

impl Consumer for AudioConsumer {
    fn name(&self) -> &'static str {
        "system-audio"
    }
    fn send(&mut self, frame: &Output) -> bool {
        self.ring.lock().unwrap().push(&frame.audio);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_primes_resamples_and_bounds() {
        let mut r = Ring::default();
        r.push(&[0.5; 100]);
        assert_eq!(r.next(1.0), [0.0; 2]);
        r.push(&vec![0.5; TARGET * 2]);
        assert_eq!(r.next(48000.0 / 44100.0), [0.5; 2]);
        let before = r.samples.len();
        for _ in 0..441 {
            r.next(48000.0 / 44100.0);
        }
        assert!((before - r.samples.len()).abs_diff(480 * 2) <= 4);
        r.push(&vec![0.1; TARGET * 20]);
        assert!(r.samples.len() <= TARGET * 2);
    }
}
