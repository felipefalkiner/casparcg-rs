//! Montagem do servidor a partir da configuração.

use crate::audio::AudioConsumer;
use crate::channel::{Channel, Consumer};
use crate::config::{Config, ConsumerConfig};
use crate::library::Library;
use crate::ndi::NdiConsumer;
use crate::osc::Osc;
use crate::screen::{GuiEvent, ScreenConsumer};
use anyhow::{Context, Result};
use std::sync::Arc;
use winit::event_loop::EventLoopProxy;

/// Começa com a versão do CasparCG para os clientes que decidem recursos por ela.
pub const VERSION: &str = concat!("2.5.1 casparcg-rs ", env!("CARGO_PKG_VERSION"));

pub struct Server {
    pub config: Config,
    pub channels: Vec<Arc<Channel>>,
    pub osc: Arc<Osc>,
    pub library: Library,
    gui: Option<EventLoopProxy<GuiEvent>>,
}

impl Server {
    pub fn start(config: Config, gui: Option<EventLoopProxy<GuiEvent>>) -> Arc<Server> {
        let osc = Arc::new(Osc::new());
        config.osc_targets.iter().for_each(|a| osc.subscribe(0, *a));
        let channels = config
            .channels
            .iter()
            .enumerate()
            .map(|(i, c)| Channel::start(i + 1, c.format.clone(), osc.clone()))
            .collect();
        let server = Arc::new(Server { config, channels, osc, library: Library::default(), gui });
        for (ch, cfg) in server.config.channels.iter().enumerate() {
            crate::log!("canal {}: {}", ch + 1, cfg.format.name);
            for (n, consumer) in cfg.consumers.iter().enumerate() {
                // Uma saída indisponível não impede o resto de funcionar.
                match server.create_consumer(ch, consumer) {
                    Ok(c) => server.channels[ch].add_consumer(config_index(consumer, n), c),
                    Err(e) => crate::log!("aviso: canal {}: {e:#}", ch + 1),
                }
            }
            for (layer, params) in &cfg.producers {
                crate::amcp::execute(&server, &format!("PLAY {}-{layer} {params}", ch + 1));
            }
        }
        server
    }

    pub fn create_consumer(&self, ch: usize, config: &ConsumerConfig) -> Result<Box<dyn Consumer>> {
        Ok(match config {
            ConsumerConfig::Screen(c) => {
                let gui = self.gui.as_ref().context("screen: servidor iniciado sem interface gráfica")?;
                Box::new(ScreenConsumer::new(gui, c.clone(), ch + 1, &self.channels[ch].format())?)
            }
            ConsumerConfig::Audio(device) => Box::new(AudioConsumer::new(device.as_deref())?),
            ConsumerConfig::Ndi(name) => {
                let default = if ch == 0 { "CasparCG".to_string() } else { format!("CasparCG {ch}") };
                Box::new(NdiConsumer::new(name.as_deref().unwrap_or(&default))?)
            }
        })
    }

    /// Encerra logo depois de a resposta sair.
    pub fn quit(&self, code: i32) {
        let gui = self.gui.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if gui.is_none_or(|g| g.send_event(GuiEvent::Quit(code)).is_err()) {
                std::process::exit(code);
            }
        });
    }
}

/// Números usados pelo CasparCG, para o REMOVE funcionar. `n` evita que duas saídas iguais colidam.
fn config_index(c: &ConsumerConfig, n: usize) -> i32 {
    match c {
        ConsumerConfig::Screen(s) => 600 + if s.key_only { 10 } else { 0 } + s.device.max(1) as i32 + n as i32 * 20,
        ConsumerConfig::Audio(_) => 500,
        ConsumerConfig::Ndi(_) => 900,
    }
}
