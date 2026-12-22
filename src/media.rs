//! Busca de arquivos nas pastas de mídia, template e dados.

use std::path::{Path, PathBuf};

pub const VIDEO_EXTENSIONS: [&str; 27] = [
    "mov", "mp4", "mxf", "mkv", "webm", "avi", "m4v", "mpg", "mpeg", "m2t", "m2ts", "ts", "mts", "dv", "flv", "h264",
    "prores", "dnxhd", "nut", "wmv", "ogv", "mp3", "wav", "flac", "ogg", "m4a", "aac",
];

/// Localiza `name` em `base` sem diferenciar maiúsculas, com ou sem extensão.
///
/// Os clientes mandam os nomes em maiúsculas e o disco pode diferenciá-los.
pub fn find(base: &Path, name: &str, extensions: &[&str]) -> Option<PathBuf> {
    let name = name.replace('\\', "/");
    if name.is_empty() {
        return None;
    }
    let ext_ok = |p: &Path| {
        let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        extensions.contains(&ext.as_str())
    };
    let absolute = Path::new(&name);
    if absolute.is_absolute() {
        if absolute.is_file() {
            return ext_ok(absolute).then(|| absolute.to_path_buf());
        }
        let found = extensions.iter().map(|e| PathBuf::from(format!("{name}.{e}"))).find(|p| p.is_file());
        return found;
    }
    let mut parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    // Não sai da pasta configurada.
    if parts.contains(&"..") {
        return None;
    }
    let file = parts.pop()?.to_lowercase();
    let mut dir = base.to_path_buf();
    for part in parts {
        let lower = part.to_lowercase();
        dir = entries(&dir).into_iter().find(|p| p.is_dir() && file_name(p) == lower)?;
    }
    let mut files: Vec<PathBuf> = entries(&dir).into_iter().filter(|p| p.is_file() && ext_ok(p)).collect();
    files.sort();
    let exact = files.iter().find(|p| file_name(p) == file);
    let stem = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().to_lowercase());
    exact.or_else(|| files.iter().find(|p| stem(p).as_deref() == Some(&file))).cloned()
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}

/// Todos os arquivos com as extensões dadas, recursivamente, e o nome usado nos comandos (sem extensão).
pub fn list(base: &Path, extensions: &[&str]) -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, base: &Path, extensions: &[&str], depth: usize, out: &mut Vec<(String, PathBuf)>) {
        for path in entries(dir) {
            if file_name(&path).starts_with('.') {
                continue;
            }
            if path.is_dir() {
                if depth < 16 && file_name(&path) != "node_modules" {
                    walk(&path, base, extensions, depth + 1, out);
                }
                continue;
            }
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if extensions.contains(&ext.as_str()) {
                if let Ok(rel) = path.strip_prefix(base) {
                    let name = rel.with_extension("").to_string_lossy().replace('\\', "/").to_uppercase();
                    out.push((name, path));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(base, base, extensions, 0, &mut out);
    out.sort();
    out
}

/// Caminho de um arquivo de dados (`DATA STORE`), restrito à pasta de dados.
pub fn data_path(base: &Path, name: &str) -> Option<PathBuf> {
    let name = name.replace('\\', "/");
    let safe = !name.is_empty() && !Path::new(&name).is_absolute() && !name.contains(':');
    (safe && !name.split('/').any(|p| p == "..")).then(|| base.join(format!("{name}.ftd")))
}

pub fn read_data(base: &Path, name: &str) -> Option<String> {
    let bytes = std::fs::read(find(base, &format!("{name}.ftd"), &["ftd"])?).ok()?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    // Arquivos antigos podem estar em Latin-1.
    Some(match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_case_insensitively_without_escaping() {
        let dir = std::env::temp_dir().join(format!("casparcg-rs-media-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Sub Dir")).unwrap();
        std::fs::write(dir.join("Sub Dir/Clip.One.MP4"), b"").unwrap();
        std::fs::write(dir.join("Sub Dir/clip.txt"), b"").unwrap();
        assert!(find(&dir, "SUB DIR/CLIP.ONE", &VIDEO_EXTENSIONS).is_some());
        assert!(find(&dir, "sub dir\\clip.one.mp4", &VIDEO_EXTENSIONS).is_some());
        assert!(find(&dir, "SUB DIR/CLIP", &VIDEO_EXTENSIONS).is_none());
        assert!(find(&dir.join("Sub Dir"), "../Sub Dir/clip.one", &VIDEO_EXTENSIONS).is_none());
        assert_eq!(list(&dir, &VIDEO_EXTENSIONS)[0].0, "SUB DIR/CLIP.ONE");
        assert!(data_path(&dir, "../x").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
