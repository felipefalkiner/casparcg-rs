//! Fontes de imagem e áudio das camadas.

use crate::amcp::AmcpError;
use crate::config::Paths;
use crate::ffmpeg::FfmpegProducer;
use crate::format::Format;
use crate::frame::{DrawFrame, Image};
use crate::html::HtmlProducer;
use crate::params;
use crate::state::State;
use crate::transform::Mat3;
use anyhow::{Context, Result};
use std::path::Path;
use std::sync::Arc;

pub trait Producer: Send {
    fn name(&self) -> &'static str;

    /// Próximo quadro, com `samples` amostras de áudio. `None` se ainda não há quadro novo.
    fn receive(&mut self, samples: usize) -> Option<DrawFrame>;

    /// Último quadro mostrado (ou o primeiro, se nada foi mostrado), sem avançar.
    fn last_frame(&mut self) -> DrawFrame;

    fn is_ready(&mut self) -> bool {
        true
    }

    fn call(&mut self, _params: &[String]) -> Result<String, AmcpError> {
        Err(AmcpError::BadParameter)
    }

    /// Índice do último quadro entregue.
    fn frame_number(&self) -> u64 {
        0
    }

    fn frame_count(&self) -> u64 {
        u64::MAX
    }

    /// Recebe o producer que estava no ar, para transições.
    fn set_leading(&mut self, _leading: Box<dyn Producer>) {}

    /// Quando a transição termina, devolve o producer que deve ocupar o lugar dela.
    fn take_following(&mut self) -> Option<Box<dyn Producer>> {
        None
    }

    /// Quantos quadros antes do fim do anterior o AUTO deve começar. `None` se ainda não dá.
    fn auto_play_delta(&mut self) -> Option<u64> {
        self.is_ready().then_some(0)
    }

    fn state(&self, _out: &mut State) {}
}

/// Quadro parado.
pub struct StillProducer {
    kind: &'static str,
    label: (&'static str, String),
    frame: DrawFrame,
}

impl StillProducer {
    pub fn frozen(frame: DrawFrame) -> StillProducer {
        StillProducer { kind: "const", label: ("", String::new()), frame: frame.without_audio() }
    }

    pub fn color(name: &str) -> Option<StillProducer> {
        let argb = parse_color(name)?;
        let [a, r, g, b] = argb.to_be_bytes();
        let mut img = Image::solid(1, 1, [b, g, r, a]);
        img.premultiply();
        let frame = DrawFrame::image(Arc::new(img));
        Some(StillProducer { kind: "color", label: ("color", name.to_string()), frame })
    }

    pub fn open_image(path: &Path, scale: ScaleMode, format: &Format) -> Result<StillProducer> {
        let reader = image::ImageReader::open(path)?.with_guessed_format()?;
        let mut img = reader.decode().with_context(|| format!("não foi possível ler {}", path.display()))?;
        let (iw, ih) = (img.width() as f64, img.height() as f64);
        let (cw, ch) = (format.width as f64, format.height as f64);
        let (w, h) = match scale {
            ScaleMode::Stretch => (cw, ch),
            ScaleMode::Original => (iw, ih),
            ScaleMode::Fit => {
                let k = (cw / iw).min(ch / ih);
                (iw * k, ih * k)
            }
            ScaleMode::Fill => {
                let k = (cw / iw).max(ch / ih);
                (iw * k, ih * k)
            }
        };
        // Reduções grandes ficam serrilhadas só com o filtro bilinear do compositor.
        if iw > w * 1.5 || ih > h * 1.5 {
            let (w, h) = (w.round().max(1.0) as u32, h.round().max(1.0) as u32);
            img = img.resize_exact(w, h, image::imageops::FilterType::Triangle);
        }
        let mut frame = DrawFrame::image(Arc::new(from_rgba(img.into_rgba8())));
        let (fx, fy) = (w / cw, h / ch);
        frame.items[0].matrix =
            Mat3::translate((1.0 - fx) / 2.0, (1.0 - fy) / 2.0).mul(&Mat3::scale(fx, fy));
        Ok(StillProducer { kind: "image", label: ("file/path", path.display().to_string()), frame })
    }
}

fn from_rgba(img: image::RgbaImage) -> Image {
    let mut out = Image::uninit(img.width() as usize, img.height() as usize);
    for (d, s) in out.data.chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
        d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
    }
    out.opaque = out.data.chunks_exact(4).all(|p| p[3] == 255);
    out.premultiply();
    out
}

impl Producer for StillProducer {
    fn name(&self) -> &'static str {
        self.kind
    }
    fn receive(&mut self, _samples: usize) -> Option<DrawFrame> {
        Some(self.frame.clone())
    }
    fn last_frame(&mut self) -> DrawFrame {
        self.frame.clone()
    }
    fn state(&self, out: &mut State) {
        if !self.label.0.is_empty() {
            out.push(self.label.0, self.label.1.as_str());
        }
    }
}

fn parse_color(name: &str) -> Option<u32> {
    if let Some(hex) = name.strip_prefix('#') {
        let value = u32::from_str_radix(hex, 16).ok()?;
        return match hex.len() {
            6 => Some(0xFF00_0000 | value),
            8 => Some(value),
            _ => None,
        };
    }
    Some(match name.to_uppercase().as_str() {
        "EMPTY" => 0,
        "BLACK" => 0xFF00_0000,
        "WHITE" => 0xFFFF_FFFF,
        "RED" => 0xFFFF_0000,
        "GREEN" => 0xFF00_FF00,
        "BLUE" => 0xFF00_00FF,
        "ORANGE" => 0xFFFF_A500,
        "YELLOW" => 0xFFFF_FF00,
        "BROWN" => 0xFFA5_2A2A,
        "GRAY" => 0xFF80_8080,
        "TEAL" => 0xFF00_8080,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScaleMode {
    Stretch,
    Fit,
    Fill,
    Original,
}

impl ScaleMode {
    pub fn from_params(p: &[String]) -> ScaleMode {
        match params::get(p, "SCALE_MODE").unwrap_or_default().to_uppercase().as_str() {
            "FIT" => ScaleMode::Fit,
            "FILL" => ScaleMode::Fill,
            "ORIGINAL" => ScaleMode::Original,
            _ => ScaleMode::Stretch,
        }
    }
}

const IMAGE_EXTENSIONS: [&str; 9] = ["png", "jpg", "jpeg", "bmp", "tga", "tif", "tiff", "gif", "webp"];

/// Cria o producer de um LOAD/LOADBG/PLAY. A ordem segue a do CasparCG: cor, mídia, imagem e HTML.
///
/// Pode demorar (abre arquivos), então roda fora da trava do canal.
pub fn create(p: &[String], format: &Format, paths: &Paths) -> Result<Box<dyn Producer>, AmcpError> {
    let name = p.first().ok_or(AmcpError::MissingParameter)?;
    if let Some(color) = StillProducer::color(name) {
        return Ok(Box::new(color));
    }
    let failed = |err: anyhow::Error| {
        crate::log!("erro: {name}: {err:#}");
        AmcpError::FileNotFound
    };
    if name.eq_ignore_ascii_case("[HTML]") {
        let url = p.get(1).ok_or(AmcpError::MissingParameter)?;
        let url = crate::html::resolve_url(url, &paths.template).unwrap_or_else(|| url.clone());
        return Ok(Box::new(HtmlProducer::open(&url, format).map_err(failed)?));
    }
    let is_url = name.contains("://");
    if is_url && !name.to_lowercase().starts_with("http") {
        if ["route://", "ndi://", "decklink://"].iter().any(|s| name.to_lowercase().starts_with(s)) {
            crate::log!("erro: {name}: este tipo de fonte não é suportado");
            return Err(AmcpError::FileNotFound);
        }
        return Ok(Box::new(FfmpegProducer::open(name, name, p, format).map_err(failed)?));
    }
    if is_url {
        let path = name.split(['?', '#']).next().unwrap_or(name);
        let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
        if crate::media::VIDEO_EXTENSIONS.contains(&ext.as_str()) || ext == "m3u8" {
            return Ok(Box::new(FfmpegProducer::open(name, name, p, format).map_err(failed)?));
        }
        return Ok(Box::new(HtmlProducer::open(name, format).map_err(failed)?));
    }
    if let Some(file) = crate::media::find(&paths.media, name, &crate::media::VIDEO_EXTENSIONS) {
        let path = file.to_string_lossy().into_owned();
        return Ok(Box::new(FfmpegProducer::open(name, &path, p, format).map_err(failed)?));
    }
    if let Some(file) = crate::media::find(&paths.media, name, &IMAGE_EXTENSIONS) {
        return Ok(Box::new(
            StillProducer::open_image(&file, ScaleMode::from_params(p), format).map_err(failed)?,
        ));
    }
    if let Some(url) = crate::html::resolve_url(name, &paths.template) {
        return Ok(Box::new(HtmlProducer::open(&url, format).map_err(failed)?));
    }
    Err(AmcpError::FileNotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(parse_color("#80FF0000"), Some(0x80FF0000));
        assert_eq!(parse_color("#00FF00"), Some(0xFF00FF00));
        assert_eq!(parse_color("red"), Some(0xFFFF0000));
        assert_eq!(parse_color("AMB"), None);
        assert_eq!(parse_color("#FFF"), None);
    }
}
