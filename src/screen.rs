//! Janelas de preview. O macOS exige que elas vivam na thread principal.

use crate::channel::{Consumer, Output};
use crate::frame::Image;
use anyhow::{Context as _, Result};
use rayon::prelude::*;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy, OwnedDisplayHandle};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId, WindowLevel};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Stretch {
    None,
    #[default]
    Fill,
    Uniform,
    UniformToFill,
}

#[derive(Clone, Debug, Default)]
pub struct ScreenConfig {
    pub name: Option<String>,
    /// Monitor, a partir de 1. Zero usa o principal.
    pub device: usize,
    pub fullscreen: bool,
    pub borderless: bool,
    pub always_on_top: bool,
    pub key_only: bool,
    pub stretch: Stretch,
    pub position: Option<(i32, i32)>,
    pub size: Option<(u32, u32)>,
}

pub enum GuiEvent {
    Open(u64, Box<ScreenConfig>, Arc<Slot>, (usize, usize), String),
    Close(u64),
    Frame(u64),
    Quit(i32),
}

/// Quadro mais recente, passado do canal para a janela.
#[derive(Default)]
pub struct Slot {
    frame: Mutex<Option<Arc<Image>>>,
    pending: AtomicBool,
    closed: AtomicBool,
}

pub struct ScreenConsumer {
    id: u64,
    slot: Arc<Slot>,
    gui: EventLoopProxy<GuiEvent>,
}

impl ScreenConsumer {
    pub fn new(
        gui: &EventLoopProxy<GuiEvent>,
        config: ScreenConfig,
        channel: usize,
        format: &crate::format::Format,
    ) -> Result<ScreenConsumer> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(Slot::default());
        let title =
            config.name.clone().unwrap_or_else(|| format!("CasparCG RS: canal {channel} ({})", format.name));
        let size = (format.width, format.height);
        gui.send_event(GuiEvent::Open(id, Box::new(config), slot.clone(), size, title))
            .ok()
            .context("a interface gráfica não está disponível")?;
        Ok(ScreenConsumer { id, slot, gui: gui.clone() })
    }
}

impl Consumer for ScreenConsumer {
    fn name(&self) -> &'static str {
        "screen"
    }
    fn send(&mut self, frame: &Output) -> bool {
        let old = self.slot.frame.lock().unwrap().replace(frame.image.clone());
        let changed = !old.is_some_and(|o| Arc::ptr_eq(&o, &frame.image));
        if changed && !self.slot.pending.swap(true, Ordering::AcqRel) {
            let _ = self.gui.send_event(GuiEvent::Frame(self.id));
        }
        !self.slot.closed.load(Ordering::Relaxed)
    }
}

impl Drop for ScreenConsumer {
    fn drop(&mut self) {
        let _ = self.gui.send_event(GuiEvent::Close(self.id));
    }
}

struct Screen {
    window: Arc<Window>,
    surface: softbuffer::Surface<OwnedDisplayHandle, Arc<Window>>,
    slot: Arc<Slot>,
    config: ScreenConfig,
}

struct Gui {
    context: softbuffer::Context<OwnedDisplayHandle>,
    screens: HashMap<u64, Screen>,
}

pub fn create_event_loop() -> Result<EventLoop<GuiEvent>> {
    Ok(EventLoop::<GuiEvent>::with_user_event().build()?)
}

/// Roda até `GuiEvent::Quit`, que encerra o processo.
pub fn run(event_loop: EventLoop<GuiEvent>) -> Result<()> {
    let context = softbuffer::Context::new(event_loop.owned_display_handle())
        .map_err(|e| anyhow::anyhow!("interface gráfica: {e}"))?;
    event_loop.run_app(&mut Gui { context, screens: HashMap::new() })?;
    Ok(())
}

impl Gui {
    fn open(
        &self,
        events: &ActiveEventLoop,
        config: ScreenConfig,
        slot: Arc<Slot>,
        (w, h): (usize, usize),
        title: String,
    ) -> Result<Screen> {
        let monitors: Vec<_> = events.available_monitors().collect();
        let monitor = match config.device {
            0 => events.primary_monitor(),
            n => monitors.get(n - 1).cloned(),
        };
        // Por padrão metade do canal, que cabe na tela de um notebook.
        let size = match config.size {
            Some((w, h)) => LogicalSize::new(w as f64, h as f64),
            None => {
                let k = (960.0 / w as f64).min(1.0);
                LogicalSize::new(w as f64 * k, h as f64 * k)
            }
        };
        let mut attributes = Window::default_attributes()
            .with_title(title)
            .with_inner_size(size)
            .with_decorations(!config.borderless)
            .with_window_level(if config.always_on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal });
        if config.fullscreen {
            attributes = attributes.with_fullscreen(Some(Fullscreen::Borderless(monitor)));
        } else if let Some((x, y)) = config.position {
            attributes = attributes.with_position(LogicalPosition::new(x, y));
        }
        let window = Arc::new(events.create_window(attributes)?);
        let surface = softbuffer::Surface::new(&self.context, window.clone())
            .map_err(|e| anyhow::anyhow!("não foi possível desenhar na janela: {e}"))?;
        Ok(Screen { window, surface, slot, config })
    }
}

impl ApplicationHandler<GuiEvent> for Gui {
    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn user_event(&mut self, events: &ActiveEventLoop, event: GuiEvent) {
        match event {
            GuiEvent::Open(id, config, slot, size, title) => {
                match self.open(events, *config, slot.clone(), size, title) {
                    Ok(screen) => drop(self.screens.insert(id, screen)),
                    Err(e) => {
                        crate::log!("erro: screen: {e:#}");
                        slot.closed.store(true, Ordering::Relaxed);
                    }
                }
            }
            GuiEvent::Close(id) => drop(self.screens.remove(&id)),
            GuiEvent::Frame(id) => {
                if let Some(s) = self.screens.get(&id) {
                    s.window.request_redraw();
                }
            }
            GuiEvent::Quit(code) => std::process::exit(code),
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, window: WindowId, event: WindowEvent) {
        let Some((&id, screen)) = self.screens.iter_mut().find(|(_, s)| s.window.id() == window) else { return };
        match event {
            WindowEvent::CloseRequested => {
                screen.slot.closed.store(true, Ordering::Relaxed);
                self.screens.remove(&id);
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = screen.draw() {
                    crate::log!("erro: screen: {e}");
                    screen.slot.closed.store(true, Ordering::Relaxed);
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed && !event.repeat => {
                let full = screen.window.fullscreen().is_some();
                match event.logical_key.as_ref() {
                    Key::Character("f" | "F") if !full => {
                        screen.window.set_fullscreen(Some(Fullscreen::Borderless(None)))
                    }
                    Key::Character("f" | "F") | Key::Named(NamedKey::Escape) => screen.window.set_fullscreen(None),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

impl Screen {
    fn draw(&mut self) -> Result<(), softbuffer::SoftBufferError> {
        self.slot.pending.store(false, Ordering::Release);
        let size = self.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return Ok(()); // minimizada
        };
        self.surface.resize(w, h)?;
        let mut buffer = self.surface.buffer_mut()?;
        let image = self.slot.frame.lock().unwrap().clone();
        match image {
            Some(img) => {
                blit(&mut buffer, size.width as usize, size.height as usize, &img, self.config.stretch, self.config.key_only)
            }
            None => buffer.fill(0),
        }
        buffer.present()
    }
}

/// Redimensiona o quadro para a janela, sobre preto.
fn blit(out: &mut [u32], w: usize, h: usize, img: &Image, stretch: Stretch, key_only: bool) {
    let (iw, ih) = (img.width as f64, img.height as f64);
    let (kx, ky) = (w as f64 / iw, h as f64 / ih);
    let (kx, ky) = match stretch {
        Stretch::None => (1.0, 1.0),
        Stretch::Fill => (kx, ky),
        Stretch::Uniform => (kx.min(ky), kx.min(ky)),
        Stretch::UniformToFill => (kx.max(ky), kx.max(ky)),
    };
    let map = |len: usize, src: usize, k: f64| -> Vec<Option<(usize, usize, u32)>> {
        let offset = (len as f64 - src as f64 * k) / 2.0;
        (0..len)
            .map(|i| {
                let p = (i as f64 + 0.5 - offset) / k;
                if p < 0.0 || p >= src as f64 {
                    return None;
                }
                let f = ((p - 0.5).max(0.0) * 256.0) as usize;
                let a = (f >> 8).min(src - 1);
                Some((a, (a + 1).min(src - 1), (f & 255) as u32))
            })
            .collect()
    };
    let (xs, ys) = (map(w, img.width, kx), map(h, img.height, ky));
    let stride = img.width * 4;
    out.par_chunks_mut(w).zip(ys).for_each(|(line, y)| {
        let Some((y0, y1, fy)) = y else { return line.fill(0) };
        let (r0, r1) = (&img.data[y0 * stride..][..stride], &img.data[y1 * stride..][..stride]);
        for (d, x) in line.iter_mut().zip(&xs) {
            let Some((x0, x1, fx)) = *x else {
                *d = 0;
                continue;
            };
            let at = |c: usize| {
                let top = r0[x0 * 4 + c] as u32 * (256 - fx) + r0[x1 * 4 + c] as u32 * fx;
                let bottom = r1[x0 * 4 + c] as u32 * (256 - fx) + r1[x1 * 4 + c] as u32 * fx;
                (top * (256 - fy) + bottom * fy) >> 16
            };
            *d = if key_only { at(3) * 0x010101 } else { at(2) << 16 | at(1) << 8 | at(0) };
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_and_exact_copy() {
        let img = Image::solid(4, 2, [1, 2, 3, 128]);
        let mut out = vec![9; 16];
        blit(&mut out, 4, 4, &img, Stretch::Uniform, false);
        assert_eq!(out[..4], [0; 4]);
        assert_eq!(out[4..12], [0x030201; 8]);
        blit(&mut out, 4, 4, &img, Stretch::Fill, true);
        assert_eq!(out, [0x808080; 16]);
    }
}
