//! Modos de vídeo do CasparCG.

use anyhow::{bail, Result};
use std::sync::RwLock;

/// Modos definidos em `<video-modes>` no casparcg.config.
static CUSTOM: RwLock<Vec<Format>> = RwLock::new(Vec::new());

#[derive(Clone, Debug, PartialEq)]
pub struct Format {
    pub name: String,
    pub width: usize,
    pub height: usize,
    pub fps_n: u32,
    pub fps_d: u32,
    /// Campos por quadro no modo original. As animações do MIXER contam quadros, não campos.
    pub fields: u32,
}

impl Format {
    /// Registra um modo próprio, com as mesmas regras do original. `rate_n / rate_d` conta quadros, não campos.
    pub fn register(name: &str, (width, height): (usize, usize), rate_n: u32, rate_d: u32, fields: u32) -> Result<()> {
        if name.is_empty() {
            bail!("video-mode sem <id>");
        }
        if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
            bail!("video-mode {name}: tamanho inválido: {width}x{height}");
        }
        if !(1..=2).contains(&fields) {
            bail!("video-mode {name}: field-count inválido: {fields}");
        }
        if rate_n == 0 || rate_d == 0 || !(1.0..=240.0).contains(&(rate_n as f64 * fields as f64 / rate_d as f64)) {
            bail!("video-mode {name}: taxa de quadros inválida: {rate_n}/{rate_d}");
        }
        let format = Format { name: name.to_string(), width, height, fps_n: rate_n * fields, fps_d: rate_d, fields };
        match Format::parse(name) {
            Some(existing) if existing == format => Ok(()),
            Some(_) => bail!("video-mode já existe: {name}"),
            None => {
                CUSTOM.write().unwrap().push(format);
                Ok(())
            }
        }
    }

    pub fn fps(&self) -> f64 {
        self.fps_n as f64 / self.fps_d as f64
    }

    /// Amostras de áudio do quadro `n`. Em 59.94 e 29.97 a quantidade alterna, sem acumular erro.
    pub fn samples_for_frame(&self, n: u64) -> usize {
        let total = |f: u64| f * crate::SAMPLE_RATE as u64 * self.fps_d as u64 / self.fps_n as u64;
        (total(n + 1) - total(n)) as usize
    }

    /// Aceita os nomes do CasparCG (`1080p5000`, `1080i5000`, `PAL`...) e os modos registrados.
    ///
    /// Modos entrelaçados rodam em progressivo na taxa de campos (1080i5000 vira 50 quadros/s),
    /// que é o movimento que se vê no ar.
    pub fn parse(name: &str) -> Option<Format> {
        let custom = CUSTOM.read().unwrap().iter().find(|f| f.name.eq_ignore_ascii_case(name.trim())).cloned();
        if custom.is_some() {
            return custom;
        }
        let upper = name.trim().to_uppercase();
        let make = |width, height, fps_n, fps_d, fields| {
            Some(Format { name: name.trim().to_string(), width, height, fps_n, fps_d, fields })
        };
        match upper.as_str() {
            "PAL" => return make(1024, 576, 50, 1, 2),
            "NTSC" => return make(720, 540, 60000, 1001, 2),
            _ => {}
        }
        let split = upper.rfind(['P', 'I'])?;
        let (size, rate) = (&upper[..split], &upper[split + 1..]);
        let (width, height) = match size {
            "576" => (1024, 576),
            "720" => (1280, 720),
            "1080" => (1920, 1080),
            "1556" => (2048, 1556),
            "DCI1080" => (2048, 1080),
            "2160" => (3840, 2160),
            "DCI2160" | "4KDCI" => (4096, 2160),
            _ => return None,
        };
        let (fps_n, fps_d) = match rate {
            "2398" => (24000, 1001),
            "2400" => (24, 1),
            "2500" => (25, 1),
            "2997" => (30000, 1001),
            "3000" => (30, 1),
            "5000" => (50, 1),
            "5994" => (60000, 1001),
            "6000" => (60, 1),
            _ => return None,
        };
        make(width, height, fps_n, fps_d, if upper.as_bytes()[split] == b'I' { 2 } else { 1 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names() {
        let f = Format::parse("1080i5000").unwrap();
        assert_eq!((f.width, f.height, f.fps()), (1920, 1080, 50.0));
        assert_eq!(Format::parse("dci2160p2500").unwrap().width, 4096);
        assert!(Format::parse("1080x50").is_none());
        assert!(Format::parse("").is_none());
    }

    #[test]
    fn audio_cadence_has_no_drift() {
        let f = Format::parse("1080p5994").unwrap();
        let total: usize = (0..60000).map(|n| f.samples_for_frame(n)).sum();
        assert_eq!(total, 48000 * 1001);
        assert_eq!(Format::parse("1080p5000").unwrap().samples_for_frame(7), 960);
    }
}
