//! Canal: relógio, composição e envio às saídas.

use crate::compositor::{self, LayerItems};
use crate::format::Format;
use crate::frame::Image;
use crate::osc::Osc;
use crate::stage::Stage;
use crate::state::State;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Quadro pronto, com o áudio correspondente.
#[derive(Clone)]
pub struct Output {
    pub image: Arc<Image>,
    pub audio: Arc<Vec<f32>>,
    pub format: Format,
}

pub trait Consumer: Send {
    fn name(&self) -> &'static str;
    /// Não pode bloquear. `false` remove a saída (janela fechada, por exemplo).
    fn send(&mut self, frame: &Output) -> bool;
}

pub struct Channel {
    pub index: usize,
    stage: Mutex<Stage>,
    consumers: Mutex<BTreeMap<i32, Box<dyn Consumer>>>,
    last: Mutex<Option<Arc<Image>>>,
    /// Quadros que passaram do prazo.
    pub late: AtomicU64,
}

impl Channel {
    pub fn start(index: usize, format: Format, osc: Arc<Osc>) -> Arc<Channel> {
        let channel = Arc::new(Channel {
            index,
            stage: Mutex::new(Stage::new(format)),
            consumers: Default::default(),
            last: Default::default(),
            late: AtomicU64::new(0),
        });
        let c = channel.clone();
        std::thread::Builder::new()
            .name(format!("canal {index}"))
            .spawn(move || c.run(&osc))
            .expect("não foi possível criar a thread do canal");
        channel
    }

    pub fn stage(&self) -> MutexGuard<'_, Stage> {
        // Um pânico em um comando não pode derrubar o canal.
        self.stage.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn format(&self) -> Format {
        self.stage().format.clone()
    }

    pub fn add_consumer(&self, index: i32, consumer: Box<dyn Consumer>) {
        self.consumers.lock().unwrap().insert(index, consumer);
    }

    pub fn remove_consumer(&self, index: i32) -> bool {
        self.consumers.lock().unwrap().remove(&index).is_some()
    }

    pub fn last_image(&self) -> Option<Arc<Image>> {
        self.last.lock().unwrap().clone()
    }

    pub fn state(&self) -> State {
        let (mut state, format) = {
            let stage = self.stage();
            (stage.state(), stage.format.clone())
        };
        state.push("framerate", vec![format.fps_n as i64, format.fps_d as i64]);
        state.push("format", format.name.as_str());
        for (i, c) in self.consumers.lock().unwrap().iter() {
            state.push(format!("output/port/{i}/consumer"), c.name());
        }
        state
    }

    fn run(&self, osc: &Osc) {
        let mut format = self.format();
        let mut start = Instant::now();
        let mut n = 0u64;
        let mut reported = (0, Instant::now());
        let mut previous: Option<(Vec<LayerItems>, Arc<Image>)> = None;
        loop {
            let (tick, current) = {
                let mut stage = self.stage();
                let samples = stage.format.samples_for_frame(n);
                (stage.tick(samples), stage.format.clone())
            };
            if current != format {
                format = current;
                start = Instant::now();
                n = 0;
            }
            // Nada mudou desde o último quadro (template parado, por exemplo): aproveita o que já está pronto.
            let image = match previous.take() {
                Some((layers, image)) if layers == tick.layers && same_size(&image, &format) => image,
                _ => Arc::new(compositor::render(&tick.layers, format.width, format.height)),
            };
            *self.last.lock().unwrap() = Some(image.clone());
            let out = Output { image, audio: Arc::new(tick.audio), format: format.clone() };
            previous = Some((tick.layers, out.image.clone()));
            self.consumers.lock().unwrap().retain(|_, c| c.send(&out));
            if osc.has_targets() {
                osc.send(self.index, &self.state());
            }

            n += 1;
            let nanos = n as u128 * 1_000_000_000 * format.fps_d as u128 / format.fps_n as u128;
            let due = start + Duration::from_nanos(nanos as u64);
            let now = Instant::now();
            if due > now {
                std::thread::sleep(due - now);
            } else if now - due > Duration::from_millis(200) {
                // Ficou muito para trás (o Mac dormiu, por exemplo): recomeça em vez de correr atrás.
                let missed = (now - due).as_secs_f64() * format.fps();
                self.late.fetch_add(missed as u64, Ordering::Relaxed);
                start = now;
                n = 0;
            } else {
                self.late.fetch_add(1, Ordering::Relaxed);
            }
            let late = self.late.load(Ordering::Relaxed);
            if late - reported.0 >= 25 && reported.1.elapsed() > Duration::from_secs(5) {
                crate::log!("aviso: canal {}: {} quadros atrasados", self.index, late - reported.0);
                reported = (late, Instant::now());
            }
        }
    }
}

fn same_size(image: &Image, format: &Format) -> bool {
    (image.width, image.height) == (format.width, format.height)
}
