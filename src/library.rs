//! Lista de mídia para CLS e CINF, no lugar do media-scanner.

use crate::media;
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Default)]
pub struct Library {
    /// Descrição por arquivo, válida enquanto tamanho e data não mudarem.
    cache: Mutex<HashMap<PathBuf, ((u64, String), String)>>,
}

const STILLS: [&str; 9] = ["png", "jpg", "jpeg", "bmp", "tga", "tif", "tiff", "gif", "webp"];

/// Tamanho e data de modificação (AAAAMMDDhhmmss).
pub fn stat(path: &Path) -> (u64, String) {
    let Ok(meta) = std::fs::metadata(path) else { return (0, "0".into()) };
    let date = meta.modified().map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y%m%d%H%M%S").to_string());
    (meta.len(), date.unwrap_or_default())
}

impl Library {
    pub fn list(&self, base: &Path) -> Vec<String> {
        let mut files = media::list(base, &media::VIDEO_EXTENSIONS);
        files.extend(media::list(base, &STILLS));
        files.sort();
        files.par_iter().filter_map(|(name, path)| self.describe(name, path)).collect()
    }

    pub fn find(&self, base: &Path, name: &str) -> Option<String> {
        let path = media::find(base, name, &media::VIDEO_EXTENSIONS).or_else(|| media::find(base, name, &STILLS))?;
        let rel = path.strip_prefix(base).ok()?.with_extension("");
        self.describe(&rel.to_string_lossy().replace('\\', "/").to_uppercase(), &path)
    }

    fn describe(&self, name: &str, path: &Path) -> Option<String> {
        let stamp = stat(path);
        if let Some((s, line)) = self.cache.lock().unwrap().get(path) {
            if *s == stamp {
                return Some(line.clone());
            }
        }
        let ext = path.extension()?.to_string_lossy().to_lowercase();
        let (kind, frames, base) = if STILLS.contains(&ext.as_str()) {
            ("STILL", 0, "0/1".to_string())
        } else {
            let info = crate::ffmpeg::probe(&path.to_string_lossy()).ok()?;
            let secs = info.duration.unwrap_or(0.0);
            if info.has_video && info.rate.1 > 0 {
                let (n, d) = info.rate;
                ("MOVIE", (secs * n as f64 / d as f64).round() as u64, format!("{d}/{n}"))
            } else {
                ("AUDIO", (secs * 48000.0).round() as u64, "1/48000".to_string())
            }
        };
        let line = format!("\"{name}\"  {kind}  {} {} {frames} {base}\r\n", stamp.0, stamp.1);
        self.cache.lock().unwrap().insert(path.to_path_buf(), (stamp, line.clone()));
        Some(line)
    }
}
